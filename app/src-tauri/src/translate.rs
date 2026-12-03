// 翻译管线(工单 06 五段式):解析 → 组批 → 流式翻译 → 校验修复 → 逐块上屏
// 断点续译:只译 trans_status != done 的块;取消保留已完成块。
use crate::batch;
use crate::blocks::{self, Block, BlockKind};
use crate::db::{ArticleRow, BlockRow, Db, ProviderRow, UsageRecord};
use crate::prompt;
use crate::providers::{self, CancelCheck, StreamStats};
use crate::sse::{SsePayload, TagStateMachine, Tagged};
use crate::validate::{self, BatchOutput, Issue};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;
use tauri::ipc::Channel;
use tauri::Emitter;
use tauri::Manager;
use tokio::sync::mpsc;

#[derive(Serialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    /// 带上 article 行:主窗直接据此建文档,不再重拉(v0.2 重拉期间早到的 block/partial 被丢)
    Created { article_id: i64, article: ArticleRow, blocks: Vec<BlockRow> },
    /// format_warn:结构签名不一致(自动重译一次后仍不一致)时的说明,空 = 正常
    Block { idx: usize, text: String, terms: String, format_warn: String },
    Partial { idx: usize, text: String },
    /// estimated:服务商没报 usage,按字数估算(验收 F10)
    Usage { prompt_tokens: i64, completion_tokens: i64, reasoning_tokens: i64, cached_tokens: i64, estimated: bool },
    /// 阶段(§2.6.5):conn 连接 / think 思考 / gen 生成
    Phase { phase: String },
    /// 首字超时,已并发重发同一请求(F11;前端在「服务商排队中」后标「已重发」)
    Hedge,
    /// 思考进度(思考关不掉时;≥100ms 节流):累计字数 + 末尾约 200 字。思考文本绝不进译文
    Thinking { chars: usize, tail: String },
    /// 会话结束明细(§2.6.6;口径见 §2.6.8,均相对会话开始)
    Metrics(SessionMetrics),
    Done { article_id: i64 },
    Error { message: String },
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct SessionMetrics {
    /// 首个正文 token(TTFT)
    pub ttft_ms: Option<i64>,
    /// 首个完整块
    pub first_block_ms: Option<i64>,
    /// 首个思考 token(有思考时)
    pub first_reasoning_ms: Option<i64>,
    /// 最后一个正文 token
    pub last_content_ms: Option<i64>,
    pub total_ms: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub reasoning_tokens: i64,
    pub cached_tokens: i64,
    pub requests: i64,
    pub batches: i64,
    pub blocks: i64,
    pub model: String,
    pub cancelled: bool,
}

/// 会话内计量(BatchCtx 经 &self 共享)
struct SessionMeter {
    t0: Instant,
    m: SessionMetrics,
    phase: &'static str,
    think_chars: usize,
    think_tail: String,
    last_think_emit: Option<Instant>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TranslateRequest {
    /// "auto" | "md" | "plain"(§2.2.5;缺省 auto:按 md 语法密度判定)
    #[serde(default)]
    pub format: Option<String>,
    pub text: String,
    pub article_id: Option<i64>,
    pub direction: String,
    pub kind: String,
    /// 热键触发(划词 / 截图 / 替换)的翻译:不进文章库列表,除非用户点「存入文章库」
    #[serde(default)]
    pub ephemeral: bool,
}

/// 事件出口:前端 Channel,或无界面流程(划词替换)的收集闭包
#[derive(Clone)]
pub struct EventSink(Arc<dyn Fn(StreamEvent) + Send + Sync>);

impl EventSink {
    pub fn channel(ch: Channel<StreamEvent>) -> Self {
        EventSink(Arc::new(move |e| {
            let _ = ch.send(e);
        }))
    }
    pub fn func(f: impl Fn(StreamEvent) + Send + Sync + 'static) -> Self {
        EventSink(Arc::new(f))
    }
    pub fn send(&self, e: StreamEvent) -> Result<(), ()> {
        (self.0)(e);
        Ok(())
    }
}

pub struct AppState {
    pub db: Arc<Db>,
    pub active: Arc<std::sync::atomic::AtomicU64>,
    pub counter: std::sync::atomic::AtomicU64,
}

pub async fn run(app: tauri::AppHandle, req: TranslateRequest, channel: EventSink, session: u64) {
    if let Err(e) = run_inner(&app, &req, &channel, session).await {
        let _ = channel.send(StreamEvent::Error { message: e.to_string() });
    }
}

/// 无界面翻译(划词替换):同一条管线(术语 / 校验修复都在),跑完把各块译文按原文分隔拼回。
/// 文章只是管线的落脚处,用完即删。会话被新翻译顶替 / 有块没译完 → Err。
pub async fn translate_to_text(app: &tauri::AppHandle, text: String, direction: String, session: u64) -> Result<String> {
    let created: Arc<std::sync::Mutex<Option<i64>>> = Default::default();
    let failed: Arc<std::sync::Mutex<Option<String>>> = Default::default();
    let sink = {
        let (created, failed) = (created.clone(), failed.clone());
        EventSink::func(move |e| match e {
            StreamEvent::Created { article_id, .. } => *created.lock().unwrap() = Some(article_id),
            StreamEvent::Error { message } => *failed.lock().unwrap() = Some(message),
            _ => {}
        })
    };
    let req = TranslateRequest { format: None, text, article_id: None, direction, kind: "replace".into(), ephemeral: true };
    let outcome = run_inner(app, &req, &sink, session).await;
    let state = app.state::<AppState>();
    let article_id = *created.lock().unwrap();
    let result = (|| {
        outcome?;
        if let Some(msg) = failed.lock().unwrap().take() {
            return Err(anyhow!(msg));
        }
        if state.active.load(Ordering::SeqCst) != session {
            return Err(anyhow!("已取消"));
        }
        let id = article_id.ok_or_else(|| anyhow!("没有可翻译的内容"))?;
        let (article, blocks) = state.db.get_article(id)?;
        if blocks.iter().any(|b| b.status != "done") {
            return Err(anyhow!("翻译未完成"));
        }
        Ok(joined_translation(&article.kind, &blocks))
    })();
    if let Some(id) = article_id {
        let _ = state.db.delete_article(id);
    }
    result
}

/// 各块译文按原文分隔拼回整篇(同前端 blocks.ts 的 toMarkdown + plainCopy):
/// 纯文本文章去掉行尾硬换行 `\` 与行首转义,其余给 Markdown
pub fn joined_translation(article_kind: &str, blocks: &[BlockRow]) -> String {
    let mut md = String::new();
    for (i, b) in blocks.iter().enumerate() {
        if i > 0 {
            md.push_str(if b.sep.is_empty() { "\n\n" } else { &b.sep });
        }
        md.push_str(if b.trans.is_empty() { &b.src } else { &b.trans });
    }
    let md = md.trim().to_string();
    if article_kind != "plain" {
        return md;
    }
    let re = |p: &str| regex::Regex::new(p).expect("内置正则");
    let s = md.replace("\\\n", "\n");
    let s = re(r"(?m)\\$").replace_all(&s, "");
    let s = re(r"(?m)^(\s*)\\([#>+*-])").replace_all(&s, "$1$2");
    let s = re(r"(?m)^(\s*)(\d+)\\([.)])").replace_all(&s, "$1$2$3");
    s.into_owned()
}

async fn run_inner(app: &tauri::AppHandle, req: &TranslateRequest, channel: &EventSink, session: u64) -> Result<()> {
    let state = app.state::<AppState>();
    let db = state.db.clone();
    let cancelled: CancelCheck = {
        let active = state.active.clone();
        Arc::new(move || active.load(Ordering::SeqCst) != session)
    };

    // Provider(全局唯一 active)
    let prov_row = db
        .active_provider()?
        .ok_or_else(|| anyhow!("尚未配置翻译 Provider:请打开设置完成配置并激活"))?;
    {
        // Keychain 读可能触发系统授权,放 blocking 线程,勿占 async worker
        let pid = prov_row.id;
        let has_key = tauri::async_runtime::spawn_blocking(move || crate::keychain::has_key(pid))
            .await
            .map_err(|e| anyhow!("keychain 任务异常: {e}"))?;
        if providers::requires_key(&prov_row.kind, &prov_row.model) && !has_key {
            return Err(anyhow!("Provider「{}」尚未配置 API Key:请打开设置填入", prov_row.name));
        }
    }
    providers::build(&prov_row)?;
    let terms = db.glossary_terms()?;

    // 文章:续译已有 or 新建入库(快捷窗翻译自动入库,工单 08)
    let article_id = match req.article_id {
        Some(id) => id,
        None => {
            // 纯文本粘贴:段内单换行保留为硬换行、行首 md 记号转义(§2.2.5)
            // 自动判定下整段是 JSON:包成代码块直通,不送模型(验收 F9:20 万字 JSON 曾被当一个段落整块送译)
            let json = req.format.as_deref().map_or(true, |f| f == "auto") && blocks::looks_like_json(&req.text);
            let plain = !json && match req.format.as_deref() {
                Some("plain") => true,
                Some("md") => false,
                _ => !blocks::looks_like_markdown(&req.text),
            };
            let text = if json {
                format!("```json\n{}\n```", req.text.trim())
            } else if plain {
                blocks::plain_to_markdown(&req.text)
            } else if req.format.as_deref() == Some("md") {
                // 用户明确选了 Markdown:把粘贴来的纯文本结构(表格 / 列表 / 标题 / 代码 / PDF 断行)尽量还原
                crate::mdguess::guess_markdown(&req.text)
            } else {
                req.text.clone()
            };
            let parsed = blocks::split_blocks(&text);
            if parsed.is_empty() {
                return Err(anyhow!("没有可翻译的内容"));
            }
            let title = blocks::derive_title(&text);
            // 纯文本文章记为 kind=plain:翻译时允许模型还原明显结构、复制时去掉 md 转义
            let kind = if plain { "plain" } else { req.kind.as_str() };
            db.create_article_with_blocks(&title, kind, &req.direction, &parsed, req.ephemeral)?
        }
    };
    let (article, all_blocks) = db.get_article(article_id)?;
    let title = article.title.clone();
    let _ = channel.send(StreamEvent::Created { article_id, article, blocks: all_blocks.clone() });

    // 待译块(非 done;code 建库时已是 done)
    let pending: Vec<usize> = all_blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| b.status != "done")
        .map(|(i, _)| i)
        .collect();
    if pending.is_empty() {
        let _ = channel.send(StreamEvent::Done { article_id });
        return Ok(());
    }

    // 机翻引擎(微软 / Google / DeepL):不走模型协议,按片段批量翻译
    if crate::mt::is_mt(&prov_row.kind) {
        let plain = db.get_article(article_id).map(|(a, _)| a.kind == "plain").unwrap_or(false);
        let job = MtJob { db: &db, row: &prov_row, article_id, plain, direction: &req.direction, terms: &terms, channel, cancel: &cancelled };
        job.run(&all_blocks, &pending).await?;
        db.touch_article(article_id)?;
        let _ = app.emit("library-changed", ());
        let _ = channel.send(StreamEvent::Done { article_id });
        return Ok(());
    }

    let (from, to) = prompt::direction_parts(&req.direction);
    let stored = crate::commands::load_prefs(&db).map_err(|e| anyhow!(e))?;
    let eff_prefs = crate::commands::effective_prefs(&stored);
    let custom_prompt = eff_prefs.custom_prompt.clone();
    // 批次策略:缓存优先 = 连续对话、串行;速度优先 = 独立请求、并发(默认 3;Ollama 本地单卡恒 1)
    let cache_mode = eff_prefs.batch_mode == "cache";
    let concurrency = if prov_row.kind == "ollama" || cache_mode { 1 } else { eff_prefs.concurrency.clamp(1, 3) as usize };
    let plain = db.get_article(article_id).map(|(a, _)| a.kind == "plain").unwrap_or(false);
    let mut system = prompt::system_prompt(&from, &to, &terms, custom_prompt.as_deref());
    if plain {
        system.push_str("\n\n");
        system.push_str(prompt::plain_text_rule());
    }

    let block_vec: Vec<Block> = all_blocks
        .iter()
        .map(|b| Block {
            kind: BlockKind::from_str(&b.kind),
            src: b.src.clone(),
            hash: String::new(),
            sep: b.sep.clone(),
            group: b.group,
        })
        .collect();
    let batches = batch::make_batches(&block_vec, &pending, &req.direction);
    let meter = std::sync::Mutex::new(SessionMeter {
        t0: Instant::now(),
        m: SessionMetrics {
            model: prov_row.model.clone(),
            batches: batches.len() as i64,
            blocks: pending.len() as i64,
            ..Default::default()
        },
        phase: "conn",
        think_chars: 0,
        think_tail: String::new(),
        last_think_emit: None,
    });
    let _ = channel.send(StreamEvent::Phase { phase: "conn".into() });

    let ctx = BatchCtx {
        meter: &meter,
        convo: cache_mode.then(|| std::sync::Mutex::new(Convo { history: Vec::new(), chars: 0 })),
        provider_row: prov_row,
        db: &db,
        article_id,
        title,
        system,
        plain,
        channel,
        cancel: cancelled,
        term_rules: terms
            .iter()
            .filter_map(|(t, tr)| {
                regex::Regex::new(&format!(r"(?i)\b{}\b", regex::escape(t)))
                    .ok()
                    .map(|re| (re, t.clone(), tr.clone()))
            })
            .collect(),
    };

    // 跨批上下文:上批末 1~2 块。首批单独先发(压首块时间),其译文作下一批上下文;
    // 并发时后续批的译文还没出来,改用前一批末 1~2 块的原文作上下文。
    let items_of = |b: &Vec<(usize, &Block)>| -> Vec<(usize, String)> { b.iter().map(|(gi, blk)| (*gi, blk.src.clone())).collect() };
    let tail2 = |v: Vec<String>| -> String { v.into_iter().rev().take(2).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n\n") };
    let mut prev = String::new();
    let mut rest = batches.iter();
    if let Some(first) = rest.next() {
        let texts = ctx.translate_batch(&items_of(first), &prev, 0).await?;
        prev = tail2(texts.into_iter().map(|(_, t)| t).collect());
    }
    let rest: Vec<&Vec<(usize, &Block)>> = rest.collect();
    if concurrency <= 1 {
        for b in rest {
            if ctx.cancelled() {
                break;
            }
            let texts = ctx.translate_batch(&items_of(b), &prev, 0).await?;
            if !texts.is_empty() {
                prev = tail2(texts.into_iter().map(|(_, t)| t).collect());
            }
        }
    } else if !rest.is_empty() && !ctx.cancelled() {
        use futures_util::stream::{self, StreamExt};
        let jobs: Vec<(Vec<(usize, String)>, String)> = rest
            .iter()
            .enumerate()
            .map(|(k, b)| {
                let ctx_text = if k == 0 { prev.clone() } else { tail2(rest[k - 1].iter().map(|(_, blk)| blk.src.clone()).collect()) };
                (items_of(b), ctx_text)
            })
            .collect();
        let mut futs = Vec::with_capacity(jobs.len());
        for (items, p) in &jobs {
            futs.push(ctx.translate_batch(items, p, 0));
        }
        let mut running = stream::iter(futs).buffer_unordered(concurrency);
        while let Some(r) = running.next().await {
            r?;
            if ctx.cancelled() {
                break;
            }
        }
    }

    db.touch_article(article_id)?;
    let _ = app.emit("library-changed", ());
    {
        let mut g = meter.lock().unwrap();
        g.m.total_ms = g.t0.elapsed().as_millis() as i64;
        g.m.cancelled = ctx.cancelled();
        let _ = channel.send(StreamEvent::Metrics(g.m.clone()));
    }
    let _ = channel.send(StreamEvent::Done { article_id });
    Ok(())
}

// ---------- 机翻引擎管线 ----------

/// 机翻:块 → 片段(segment.rs)→ 按引擎上限组请求、3 路并发 → 逆转回 Markdown → 结构签名校验 → 逐块落库上屏。
/// 没有 token,用量表记字符数(batch_chars),SessionMetrics 的 model 写引擎名。
struct MtJob<'a> {
    db: &'a Db,
    row: &'a ProviderRow,
    article_id: i64,
    plain: bool,
    direction: &'a str,
    terms: &'a [(String, String)],
    channel: &'a EventSink,
    cancel: &'a CancelCheck,
}

/// 一次机翻会话里各组共享的只读上下文
struct MtGroupCtx<'a> {
    engine: &'a dyn crate::mt::MtEngine,
    prepared: &'a [(usize, crate::mt::segment::Prepared)],
    all_blocks: &'a [BlockRow],
    metrics: &'a std::sync::Mutex<SessionMetrics>,
    from: Option<&'a str>,
    to: &'a str,
    html: bool,
    max_n: usize,
    max_chars: usize,
    t0: Instant,
}

/// 同时在途的机翻请求组数
const MT_CONCURRENCY: usize = 3;

impl MtJob<'_> {
    async fn run(&self, all_blocks: &[BlockRow], pending: &[usize]) -> Result<()> {
        let row = self.row.clone();
        let engine = tauri::async_runtime::spawn_blocking(move || crate::mt::build(&row))
            .await
            .map_err(|e| anyhow!("引擎初始化异常: {e}"))??;
        let (from, to) = crate::mt::split_direction(self.direction);
        // 语言不支持(自定义语言等)提前报清楚
        crate::mt::lang_code(&self.row.kind, &to, true)?;
        if let Some(f) = &from {
            crate::mt::lang_code(&self.row.kind, f, false)?;
        }
        let html = engine.html();
        let (max_n, max_chars) = engine.limits();
        let rules: Vec<(regex::Regex, String, String)> = self
            .terms
            .iter()
            .filter_map(|(t, tr)| regex::Regex::new(&format!(r"(?i)\b{}\b", regex::escape(t))).ok().map(|re| (re, t.clone(), tr.clone())))
            .collect();
        let prepared: Vec<(usize, crate::mt::segment::Prepared)> =
            pending.iter().map(|&i| (i, crate::mt::segment::prepare(&all_blocks[i].src, html, &rules))).collect();

        // 组:连续的块装进一组,直到片段数 / 字符数到上限(单块超限自成一组,组内再分请求)
        let mut groups: Vec<Vec<usize>> = Vec::new(); // prepared 下标
        let (mut n, mut chars) = (0usize, 0usize);
        for (k, (_, p)) in prepared.iter().enumerate() {
            let pn = p.segments.len();
            let pc: usize = p.segments.iter().map(|s| s.chars().count()).sum();
            if groups.is_empty() || n + pn > max_n || chars + pc > max_chars {
                groups.push(Vec::new());
                n = 0;
                chars = 0;
            }
            groups.last_mut().unwrap().push(k);
            n += pn;
            chars += pc;
        }

        let t0 = Instant::now();
        let metrics = std::sync::Mutex::new(SessionMetrics {
            model: self.row.name.clone(),
            batches: groups.len() as i64,
            blocks: pending.len() as i64,
            ..Default::default()
        });
        let _ = self.channel.send(StreamEvent::Phase { phase: "gen".into() });

        use futures_util::stream::{self, StreamExt};
        let ctx = MtGroupCtx { engine: &*engine, prepared: &prepared, all_blocks, metrics: &metrics, from: from.as_deref(), to: to.as_str(), html, max_n, max_chars, t0 };
        // 装箱:async 闭包里借用的高阶生命周期推断不出 Send(tauri spawn 要求),逐个装箱规避
        type GroupFut<'f> = std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'f>>;
        let jobs: Vec<GroupFut<'_>> = groups.iter().map(|g| Box::pin(self.run_group(&ctx, g)) as GroupFut<'_>).collect();
        let mut running = stream::iter(jobs).buffer_unordered(MT_CONCURRENCY);
        let mut failure: Option<anyhow::Error> = None;
        while let Some(r) = running.next().await {
            if let Err(e) = r {
                failure = Some(e);
                break;
            }
        }
        drop(running);
        let mut m = metrics.into_inner().unwrap();
        m.total_ms = t0.elapsed().as_millis() as i64;
        m.cancelled = (self.cancel)();
        let _ = self.channel.send(StreamEvent::Metrics(m));
        match failure {
            Some(e) => Err(anyhow!("{}翻译失败:{e}", self.row.name)),
            None => Ok(()),
        }
    }

    async fn run_group(&self, c: &MtGroupCtx<'_>, g: &[usize]) -> Result<()> {
        if (self.cancel)() {
            return Ok(());
        }
        let texts: Vec<String> = g.iter().flat_map(|&k| c.prepared[k].1.segments.iter().cloned()).collect();
        let mut out: Vec<String> = Vec::with_capacity(texts.len());
        for idx in crate::mt::pack(&texts, c.max_n, c.max_chars) {
            let part: Vec<String> = idx.iter().map(|&i| texts[i].clone()).collect();
            let started = Instant::now();
            let res = c.engine.translate(&part, c.from, c.to).await?;
            let ms = started.elapsed().as_millis() as i64;
            let _ = self.db.insert_usage(&UsageRecord {
                provider_id: self.row.id,
                article_id: Some(self.article_id),
                kind: "translate".into(),
                prompt_tokens: 0,
                completion_tokens: 0,
                latency_ms: ms,
                ttft_ms: Some(ms),
                first_block_ms: None,
                first_byte_ms: None,
                reasoning_tokens: 0,
                cached_tokens: 0,
                batch_blocks: g.len() as i64,
                batch_chars: part.iter().map(|s| s.chars().count() as i64).sum(),
                model: self.row.name.clone(),
                sig_retry: 0,
                estimated: false,
                hedged: false,
            });
            c.metrics.lock().unwrap().requests += 1;
            out.extend(res);
        }
        if (self.cancel)() {
            return Ok(());
        }
        let mut off = 0;
        for &k in g {
            let (gi, p) = &c.prepared[k];
            let n = p.segments.len();
            let text = p.finish(&out[off..off + n], c.html);
            off += n;
            self.finish_block(*gi, &c.all_blocks[*gi].src, text, &p.hits);
            let mut m = c.metrics.lock().unwrap();
            let ms = c.t0.elapsed().as_millis() as i64;
            m.first_block_ms.get_or_insert(ms);
            m.ttft_ms.get_or_insert(ms);
            m.last_content_ms = Some(ms);
        }
        Ok(())
    }

    fn finish_block(&self, gi: usize, src: &str, text: String, hits: &[(String, String)]) {
        let diffs = if self.plain { validate::structure_diff_relaxed(src, &text) } else { validate::structure_diff(src, &text) };
        let warn = if diffs.is_empty() { String::new() } else { validate::diff_summary_zh(&diffs) };
        let terms_json = if hits.is_empty() { String::new() } else { serde_json::to_string(hits).unwrap_or_default() };
        let _ = self.db.update_block(self.article_id, gi, &text, "done");
        let _ = self.db.update_block_warn(self.article_id, gi, &warn);
        if !terms_json.is_empty() {
            let _ = self.db.update_block_terms(self.article_id, gi, &terms_json);
        }
        let _ = self.channel.send(StreamEvent::Block { idx: gi, text, terms: terms_json, format_warn: warn });
    }
}

/// 连续对话模式(「缓存优先」):整篇文章作为一段对话,每批 = 一轮 user / assistant;
/// 前面的轮次原样保留 → 每次请求的前缀都与上一次相同 → 服务商前缀缓存几乎全部命中。
struct Convo {
    history: Vec<(String, String)>,
    chars: usize,
}

/// 历史超过这么多字符(约 8k tokens)就重开一段对话(缓存重建一次)
const CONVO_MAX_CHARS: usize = 24_000;

struct BatchCtx<'a> {
    meter: &'a std::sync::Mutex<SessionMeter>,
    /// Some = 缓存优先(连续对话,串行);None = 速度优先(独立请求,可并发)
    convo: Option<std::sync::Mutex<Convo>>,
    provider_row: ProviderRow,
    db: &'a Db,
    article_id: i64,
    title: String,
    system: String,
    /// 纯文本文章:结构签名只比 URL 与行内码(允许模型还原列表 / 标题)
    plain: bool,
    channel: &'a EventSink,
    cancel: CancelCheck,
    /// 译后自动替换规则(工单 06:程序校验替换 + chip 标记)
    term_rules: Vec<(regex::Regex, String, String)>,
}

/// 术语替换:全词、大小写不敏感;代码 span/围栏(`…`、``…``、```…```)内不替换
/// (协议要求代码原样保留);返回替换后文本与命中列表(同术语跨段去重)
fn apply_terms(text: &str, rules: &[(regex::Regex, String, String)]) -> (String, Vec<(String, String)>) {
    let mut out = String::with_capacity(text.len());
    let mut hits: Vec<(String, String)> = Vec::new();
    for (seg, is_code) in split_code_spans(text) {
        if is_code {
            out.push_str(&seg);
            continue;
        }
        let mut t = seg;
        for (re, from, to) in rules {
            if re.is_match(&t) {
                t = re.replace_all(&t, to.as_str()).to_string();
                if !hits.contains(&(from.clone(), to.clone())) {
                    hits.push((from.clone(), to.clone()));
                }
            }
        }
        out.push_str(&t);
    }
    (out, hits)
}

/// 按反引号把文本切成 [(片段, 是否代码)]:n 个反引号开、恰好 n 个反引号闭;
/// n≥3 的围栏同样被覆盖;未闭合的反引号按普通文本处理
fn split_code_spans(text: &str) -> Vec<(String, bool)> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<(String, bool)> = Vec::new();
    let mut plain = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '`' {
            plain.push(chars[i]);
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && chars[i] == '`' {
            i += 1;
        }
        let n = i - start;
        // 找「恰好 n 个」反引号的闭合运行(更长运行如 n+2 不算,继续扫)
        let mut run = 0usize;
        let mut close = None;
        let mut j = i;
        while j < chars.len() {
            if chars[j] == '`' {
                run += 1;
                if run == n && (j + 1 >= chars.len() || chars[j + 1] != '`') {
                    close = Some(j);
                    break;
                }
            } else {
                run = 0;
            }
            j += 1;
        }
        match close {
            Some(c) => {
                if !plain.is_empty() {
                    out.push((std::mem::take(&mut plain), false));
                }
                out.push((chars[start..=c].iter().collect(), true));
                i = c + 1;
            }
            None => plain.extend(chars[start..i].iter()),
        }
    }
    if !plain.is_empty() {
        out.push((plain, false));
    }
    out
}

enum Step {
    Payload(SsePayload),
    Closed,
    ProviderDone(Result<StreamStats>),
}

impl BatchCtx<'_> {
    fn cancelled(&self) -> bool {
        (self.cancel)()
    }

    /// 有正文但解析出的块比预期少:把原始输出打到终端并存 app_state(诊断协议不符)
    fn log_unparsed(&self, out: &[Tagged], raw: &str, expected: usize) {
        if out.len() >= expected || raw.trim().is_empty() {
            return;
        }
        if expected == 1 && out.len() == 1 {
            return;
        }
        let head: String = raw.chars().take(1200).collect();
        eprintln!("[译读] 期望 {expected} 块,只解析出 {} 块。原始输出开头:\n{head}\n[译读] ---- 原始输出结束 ----", out.len());
        let _ = self.db.set_state("debug_last_unparsed", raw);
    }

    /// 一次 HTTP 请求结束:写 usage_log(含计时埋点)并推 usage 事件
    /// prompt_est:本请求输入(system + 历史 + user)的估算 token;raw:已收到的正文。服务商没报 usage 时据此估算(F10)
    #[allow(clippy::too_many_arguments)]
    fn record_usage(&self, stats: &StreamStats, elapsed_ms: i64, items: &[(usize, String)], first_block_ms: Option<i64>, sig_retry: bool, prompt_est: i64, raw: &str, hedged: bool) {
        if stats.thinking_unsupported {
            let _ = self.db.mark_provider_thinking_unsupported(self.provider_row.id);
        }
        let u = resolve_usage(stats, prompt_est, raw);
        // 什么都没产出的请求(粘贴即译时新粘贴顶替旧会话、连接即失败)不入用量表,免得拉低请求数与首字中位数
        if u.prompt == 0 && u.completion == 0 && stats.first_content_ms.is_none() {
            return;
        }
        let _ = self.db.insert_usage(&UsageRecord {
            provider_id: self.provider_row.id,
            article_id: Some(self.article_id),
            kind: "translate".into(),
            prompt_tokens: u.prompt,
            completion_tokens: u.completion,
            latency_ms: elapsed_ms,
            ttft_ms: stats.first_content_ms,
            first_block_ms,
            first_byte_ms: stats.first_byte_ms,
            reasoning_tokens: u.reasoning,
            cached_tokens: stats.cached_tokens,
            batch_blocks: items.len() as i64,
            batch_chars: items.iter().map(|(_, s)| s.chars().count() as i64).sum(),
            model: self.provider_row.model.clone(),
            sig_retry: if sig_retry { items.len() as i64 } else { 0 },
            estimated: u.estimated,
            hedged,
        });
        {
            let mut g = self.meter.lock().unwrap();
            g.m.prompt_tokens += u.prompt;
            g.m.completion_tokens += u.completion;
            g.m.reasoning_tokens += u.reasoning;
            g.m.cached_tokens += stats.cached_tokens;
            g.m.requests += 1;
        }
        if u.prompt > 0 || u.completion > 0 {
            let _ = self.channel.send(StreamEvent::Usage {
                prompt_tokens: u.prompt,
                completion_tokens: u.completion,
                reasoning_tokens: u.reasoning,
                cached_tokens: stats.cached_tokens,
                estimated: u.estimated,
            });
        }
    }

    /// 单次请求:流式上屏(partial 打字机 + 完成块即写库即推送),返回 (完整块, raw, 统计)
    async fn request(&self, items: &[(usize, String)], prev: &str) -> Result<(Vec<Tagged>, String, StreamStats)> {
        self.request_with_note(items, prev, None).await
    }

    fn structure_diff(&self, src: &str, out: &str) -> Vec<String> {
        if self.plain {
            validate::structure_diff_relaxed(src, out)
        } else {
            validate::structure_diff(src, out)
        }
    }

    /// 当前对话历史(速度优先模式恒空)
    fn history(&self) -> Vec<(String, String)> {
        self.convo.as_ref().map(|c| c.lock().unwrap().history.clone()).unwrap_or_default()
    }

    /// 本批的 user 消息:对话首轮带标题与参考上下文;后续轮次上文已在历史里,只放待译片段
    fn batch_user(&self, items: &[(usize, String)], prev: &str, first_turn: bool) -> String {
        let sources: Vec<&str> = items.iter().map(|(_, s)| s.as_str()).collect();
        if first_turn {
            prompt::user_msg(&self.title, if prev.is_empty() { None } else { Some(prev) }, &sources)
        } else {
            prompt::continue_msg(&sources)
        }
    }

    /// 一批完成:把(user, 规范化的 assistant 输出)追加进对话;超长则清空,下批重开
    fn append_turn(&self, user: String, blocks: &[Tagged]) {
        let Some(c) = &self.convo else { return };
        let mut sorted: Vec<&Tagged> = blocks.iter().collect();
        sorted.sort_by_key(|t| t.id);
        let assistant: String = sorted
            .iter()
            .map(|t| format!("<t id=\"{}\">{}</t>", t.id, prompt::escape_protocol(&t.text)))
            .collect::<Vec<_>>()
            .join("\n");
        let mut g = c.lock().unwrap();
        g.chars += user.chars().count() + assistant.chars().count();
        g.history.push((user, assistant));
        if g.chars > CONVO_MAX_CHARS {
            g.history.clear();
            g.chars = 0;
        }
    }

    /// note:结构签名不一致时附在用户消息末尾的修正说明(§2.2.4 带差异说明重译)
    async fn request_with_note(&self, items: &[(usize, String)], prev: &str, note: Option<&str>) -> Result<(Vec<Tagged>, String, StreamStats)> {
        let history = self.history();
        let mut user = self.batch_user(items, prev, history.is_empty());
        if let Some(n) = note {
            user.push_str(&format!(
                "\nYour previous translation of these segments broke the Markdown structure. Keep the structure identical to the source this time:\n{n}\n"
            ));
        }
        let provider = providers::build(&self.provider_row)?;
        let system = self.system.clone();
        let prompt_est = providers::estimate_tokens(&system)
            + history.iter().map(|(u, a)| providers::estimate_tokens(u) + providers::estimate_tokens(a)).sum::<i64>()
            + providers::estimate_tokens(&user);
        let cancel = self.cancel.clone();
        let t0 = Instant::now();
        let hedge = providers::hedge_enabled(&self.provider_row.kind, &self.provider_row.extra);
        let spawn_req = {
            let (system, history, user) = (system.clone(), history.clone(), user.clone());
            move |provider: Box<dyn providers::Provider>, cancel: CancelCheck| {
                let (tx, rx) = mpsc::unbounded_channel();
                let (system, history, user) = (system.clone(), history.clone(), user.clone());
                let handle = tauri::async_runtime::spawn(async move { provider.stream_chat(&system, &history, &user, tx, cancel).await });
                (rx, handle)
            }
        };
        let (rx_a, handle_a) = spawn_req(provider, cancel.clone());
        // 首字超时并发重发(F11):A 在 HEDGE_AFTER_MS 内没有任何输出 → 再发 B,谁先出字用谁,另一个中止
        let race = race_first_payload(rx_a, handle_a, hedge, providers::HEDGE_AFTER_MS, || {
            if (self.cancel)() {
                return None;
            }
            let _ = self.channel.send(StreamEvent::Hedge);
            let b = providers::build(&self.provider_row).ok()?;
            Some(spawn_req(b, cancel.clone()))
        })
        .await;
        let (mut rx, mut handle, first, hedged) = race;
        // 胜者若是 B,它的计时以 B 发出为起点 → 入库前平移回本次请求起点
        let offset_ms = if hedged { providers::HEDGE_AFTER_MS as i64 } else { 0 };
        let shift = |s: StreamStats| shift_stats(s, offset_ms);

        let mut machine = TagStateMachine::new();
        let mut raw = String::new();
        let mut out: Vec<Tagged> = Vec::new();
        let mut first_block_ms: Option<i64> = None;
        if let Some(p) = first {
            process_payload(self, p, items, &mut machine, &mut raw, &mut out, &t0, &mut first_block_ms);
        }
        loop {
            let step = tokio::select! {
                m = rx.recv() => match m {
                    Some(p) => Step::Payload(p),
                    None => Step::Closed,
                },
                res = &mut handle => Step::ProviderDone(res.map_err(|e| anyhow!("provider 任务异常: {e}")).and_then(|r| r)),
            };
            match step {
                Step::Payload(p) => process_payload(self, p, items, &mut machine, &mut raw, &mut out, &t0, &mut first_block_ms),
                Step::Closed => {
                    // tx 断开 = provider 已结束,join 立即就绪
                    let res = handle.await.map_err(|e| anyhow!("provider 任务异常: {e}")).and_then(|r| r);
                    while let Ok(p) = rx.try_recv() {
                        process_payload(self, p, items, &mut machine, &mut raw, &mut out, &t0, &mut first_block_ms);
                    }
                    let stats = match res {
                        Ok(s) => shift(s),
                        Err(e) => {
                            // 流中途出错:已产出的部分照样计费 → 按字数估算入库(F10)
                            self.record_usage(&StreamStats::default(), t0.elapsed().as_millis() as i64, items, first_block_ms, note.is_some(), prompt_est, &raw, hedged);
                            return Err(e);
                        }
                    };
                    self.record_usage(&stats, t0.elapsed().as_millis() as i64, items, first_block_ms, note.is_some(), prompt_est, &raw, hedged);
                    self.log_unparsed(&out, &raw, items.len());
                    let (out, raw) = single_fallback(out, raw, items.len());
                    return Ok((out, raw, stats));
                }
                Step::ProviderDone(Ok(stats)) => {
                    let stats = shift(stats);
                    // provider 已结束:收干通道内残留载荷再返回
                    while let Ok(p) = rx.try_recv() {
                        process_payload(self, p, items, &mut machine, &mut raw, &mut out, &t0, &mut first_block_ms);
                    }
                    self.record_usage(&stats, t0.elapsed().as_millis() as i64, items, first_block_ms, note.is_some(), prompt_est, &raw, hedged);
                    self.log_unparsed(&out, &raw, items.len());
                    let (out, raw) = single_fallback(out, raw, items.len());
                    return Ok((out, raw, stats));
                }
                Step::ProviderDone(Err(e)) => {
                    while let Ok(p) = rx.try_recv() {
                        process_payload(self, p, items, &mut machine, &mut raw, &mut out, &t0, &mut first_block_ms);
                    }
                    self.record_usage(&StreamStats::default(), t0.elapsed().as_millis() as i64, items, first_block_ms, note.is_some(), prompt_est, &raw, hedged);
                    return Err(e);
                }
            }
        }
    }

    /// 一批(含四级修复梯度 + length 减半):返回 (全局 idx, 译文) 列表。
    /// 递归(length 减半)async fn 需要 boxing。
    fn translate_batch<'a>(
        &'a self,
        items: &'a [(usize, String)],
        prev: &'a str,
        depth: usize,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<(usize, String)>>> + Send + 'a>> {
        Box::pin(self.translate_batch_inner(items, prev, depth))
    }

    async fn translate_batch_inner(&self, items: &[(usize, String)], prev: &str, depth: usize) -> Result<Vec<(usize, String)>> {
        let expected: Vec<u32> = (1..=items.len() as u32).collect();
        let (mut blocks, mut raw, stats) = self.request(items, prev).await?;

        // finish_reason=length → 该批减半重试(递归,深度封顶)
        if stats.finish_reason.as_deref() == Some("length") && items.len() > 1 && depth < 2 && !self.cancelled() {
            let mid = items.len() / 2;
            let mut all = self.translate_batch(&items[..mid], prev, depth + 1).await?;
            all.extend(self.translate_batch(&items[mid..], prev, depth + 1).await?);
            return Ok(all);
        }

        // 多块请求一块都没解析出来(模型换了输出格式):重发整批多半同样失败 → 直接逐块单发
        if blocks.is_empty() && items.len() > 1 && !raw.trim().is_empty() && !self.cancelled() {
            eprintln!("[译读] {} 块的批次一块都没解析出,改为逐块单发", items.len());
            for (k, item) in items.iter().enumerate() {
                if self.cancelled() {
                    break;
                }
                if let Ok((single, _, _)) = self.request(std::slice::from_ref(item), prev).await {
                    if let Some(t) = single.into_iter().next() {
                        blocks.push(Tagged { id: k as u32 + 1, text: t.text });
                    }
                }
            }
            raw = blocks.iter().map(|b| format!("<t id=\"{}\">{}</t>", b.id, b.text)).collect();
        }

        let sources: Vec<&str> = items.iter().map(|(_, s)| s.as_str()).collect();
        for round in 0..4 {
            if self.cancelled() {
                break;
            }
            let issues = validate::validate(
                &expected,
                &BatchOutput { blocks: blocks.clone(), raw: raw.clone() },
                &sources,
            );
            if issues.is_empty() {
                break;
            }
            let missing: Vec<u32> = match issues.iter().find(|i| matches!(i, Issue::MissingBlocks(_))) {
                Some(Issue::MissingBlocks(m)) => m.clone(),
                _ => vec![],
            };
            // L1:id 对齐补救(块数对但 id 错乱)
            if blocks.len() == expected.len() {
                if let Some(fixed) = validate::realign_by_position(&blocks, &expected) {
                    blocks = fixed;
                    continue;
                }
            }
            // L2:缺块单发
            if !missing.is_empty() && round < 2 {
                let sub: Vec<(usize, String)> = missing
                    .iter()
                    .filter_map(|id| items.get((*id as usize).wrapping_sub(1)).cloned())
                    .collect();
                if !sub.is_empty() {
                    if let Ok((extra, _, _)) = self.request(&sub, prev).await {
                        // 子请求里重新编号 1..n:映射回本批 id(v0.2 起此处误用子请求 id)
                        for t in extra {
                            let Some(&id) = missing.get((t.id as usize).wrapping_sub(1)) else { continue };
                            if !blocks.iter().any(|b| b.id == id) {
                                blocks.push(Tagged { id, text: t.text });
                            }
                        }
                        blocks.sort_by_key(|b| b.id);
                        continue;
                    }
                }
            }
            // L3:整批重试一次
            if round == 2 {
                let (retry_blocks, retry_raw, _) = self.request(items, prev).await?;
                blocks = retry_blocks;
                raw = retry_raw;
                continue;
            }
            // L4:逐块串行
            if round == 3 {
                let got: Vec<u32> = blocks.iter().map(|b| b.id).collect();
                for id in expected.iter().copied().filter(|id| !got.contains(id)) {
                    if self.cancelled() {
                        break;
                    }
                    let Some(item) = items.get((id as usize).wrapping_sub(1)) else { continue };
                    if let Ok((single, _, _)) = self.request(std::slice::from_ref(item), prev).await {
                        if let Some(t) = single.into_iter().next() {
                            blocks.push(Tagged { id, text: t.text }); // 单发请求 id 恒为 1,映射回本批 id
                        }
                    }
                }
                blocks.sort_by_key(|b| b.id);
                continue;
            }
        }

        // 结构签名(§2.2.4):不一致 → 带差异说明自动重译这些块一次 → 仍不一致保留译文并标「格式可能有误」
        let mut warns: std::collections::HashMap<u32, String> = Default::default();
        if !self.cancelled() {
            let src_of = |id: u32| items.get((id as usize).wrapping_sub(1)).map(|(_, s)| s.as_str());
            let bad: Vec<(u32, Vec<String>)> = blocks
                .iter()
                .filter_map(|t| {
                    let d = self.structure_diff(src_of(t.id)?, &t.text);
                    (!d.is_empty()).then_some((t.id, d))
                })
                .collect();
            if !bad.is_empty() {
                let sub: Vec<(usize, String)> = bad.iter().filter_map(|(id, _)| items.get((*id as usize).wrapping_sub(1)).cloned()).collect();
                let note: String = bad
                    .iter()
                    .enumerate()
                    .map(|(k, (_, d))| format!("- segment {}: {}", k + 1, d.join("; ")))
                    .collect::<Vec<_>>()
                    .join("\n");
                let retry = self.request_with_note(&sub, prev, Some(&note)).await.ok().map(|(r, _, _)| r).unwrap_or_default();
                for (k, (id, d0)) in bad.iter().enumerate() {
                    let src = src_of(*id).unwrap_or("");
                    match retry.iter().find(|r| r.id == k as u32 + 1) {
                        Some(r) => {
                            let d1 = self.structure_diff(src, &r.text);
                            if let Some(b) = blocks.iter_mut().find(|b| b.id == *id) {
                                b.text = r.text.clone();
                            }
                            if !d1.is_empty() {
                                warns.insert(*id, validate::diff_summary_zh(&d1));
                            }
                        }
                        None => {
                            warns.insert(*id, validate::diff_summary_zh(d0));
                        }
                    }
                }
            }
        }

        // 终值落库 + 推送(流式期间已推过的按 idx 覆盖)
        let mut result = Vec::new();
        for t in &blocks {
            let Some((gi, _)) = items.get((t.id as usize).wrapping_sub(1)) else { continue };
            let warn = warns.get(&t.id).cloned().unwrap_or_default();
            let _ = self.db.update_block_warn(self.article_id, *gi, &warn);
            let (text, hits) = apply_terms(&t.text, &self.term_rules);
            let terms_json = if hits.is_empty() {
                String::new()
            } else {
                serde_json::to_string(&hits).unwrap_or_default()
            };
            let _ = self.db.update_block(self.article_id, *gi, &text, "done");
            if !terms_json.is_empty() {
                let _ = self.db.update_block_terms(self.article_id, *gi, &terms_json);
            }
            let _ = self.channel.send(StreamEvent::Block { idx: *gi, text: text.clone(), terms: terms_json, format_warn: warn });
            result.push((*gi, text));
        }
        // 连续对话:本批作为一轮写入历史(只记顶层批;length 减半的子批不入历史)
        if depth == 0 && self.convo.is_some() && !blocks.is_empty() {
            let first_turn = self.history().is_empty();
            let user = self.batch_user(items, prev, first_turn);
            self.append_turn(user, &blocks);
        }

        // 梯度走完仍有缺失 → 报错但继续后面的批
        let done_ids: std::collections::HashSet<u32> = blocks.iter().map(|b| b.id).collect();
        let still_missing: Vec<u32> = expected.iter().copied().filter(|id| !done_ids.contains(id)).collect();
        if !still_missing.is_empty() && !self.cancelled() {
            let _ = self.channel.send(StreamEvent::Error {
                message: format!("本批 {} 块经修复仍未完成,已保留待译状态", still_missing.len()),
            });
        }
        Ok(result)
    }
}

/// 单块请求但回复里没有任何标签:整段回复(去掉零散标签)就是译文;补成标准 raw 以过校验
fn single_fallback(out: Vec<Tagged>, raw: String, expected: usize) -> (Vec<Tagged>, String) {
    if expected != 1 || !out.is_empty() || raw.trim().is_empty() {
        return (out, raw);
    }
    static TAG: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let tag = TAG.get_or_init(|| regex::Regex::new(r#"<\s*/?\s*[ts](\s+id\s*=[^>]*)?\s*>"#).unwrap());
    let text = prompt::unescape_protocol(tag.replace_all(&raw, "").trim());
    if text.is_empty() {
        return (out, raw);
    }
    let fixed = format!("<t id=\"1\">{text}</t>");
    (vec![Tagged { id: 1, text }], fixed)
}

fn process_payload(
    ctx: &BatchCtx<'_>,
    p: SsePayload,
    items: &[(usize, String)],
    machine: &mut TagStateMachine,
    raw: &mut String,
    out: &mut Vec<Tagged>,
    t0: &Instant,
    first_block_ms: &mut Option<i64>,
) {
    // Reasoning 不进状态机与 raw(思考文本绝不进译文):只计时 + 节流推思考进度
    let d = match p {
        SsePayload::Reasoning(r) => {
            let mut g = ctx.meter.lock().unwrap();
            let now_ms = g.t0.elapsed().as_millis() as i64;
            g.m.first_reasoning_ms.get_or_insert(now_ms);
            g.think_chars += r.chars().count();
            g.think_tail.push_str(&r);
            let n = g.think_tail.chars().count();
            if n > 400 {
                g.think_tail = g.think_tail.chars().skip(n - 200).collect();
            }
            if g.phase != "think" {
                g.phase = "think";
                let _ = ctx.channel.send(StreamEvent::Phase { phase: "think".into() });
            }
            let due = g.last_think_emit.map_or(true, |t| t.elapsed().as_millis() >= 100);
            if due {
                g.last_think_emit = Some(Instant::now());
                let tail: String = {
                    let n = g.think_tail.chars().count();
                    g.think_tail.chars().skip(n.saturating_sub(200)).collect()
                };
                let _ = ctx.channel.send(StreamEvent::Thinking { chars: g.think_chars, tail });
            }
            return;
        }
        SsePayload::Delta(d) => d,
        _ => return,
    };
    {
        let mut g = ctx.meter.lock().unwrap();
        let now_ms = g.t0.elapsed().as_millis() as i64;
        g.m.ttft_ms.get_or_insert(now_ms);
        g.m.last_content_ms = Some(now_ms);
        if g.phase != "gen" {
            if g.phase == "think" && g.think_chars > 0 {
                // 收尾推一次完整的思考字数
                let n = g.think_tail.chars().count();
                let tail: String = g.think_tail.chars().skip(n.saturating_sub(200)).collect();
                let _ = ctx.channel.send(StreamEvent::Thinking { chars: g.think_chars, tail });
            }
            g.phase = "gen";
            let _ = ctx.channel.send(StreamEvent::Phase { phase: "gen".into() });
        }
    }
    raw.push_str(&d);
    for t in machine.feed(&d) {
        // 协议转义还原(§2.2.6):发送前把源文里的 <s / </s / <t / </t 转成 &lt;…
        let t = Tagged { id: t.id, text: prompt::unescape_protocol(&t.text) };
        let Some((gi, _)) = items.get((t.id as usize).wrapping_sub(1)) else { continue };
        if first_block_ms.is_none() {
            *first_block_ms = Some(t0.elapsed().as_millis() as i64);
        }
        {
            let mut g = ctx.meter.lock().unwrap();
            let now_ms = g.t0.elapsed().as_millis() as i64;
            g.m.first_block_ms.get_or_insert(now_ms);
        }
        let (text, hits) = apply_terms(&t.text, &ctx.term_rules);
        let terms_json = if hits.is_empty() {
            String::new()
        } else {
            serde_json::to_string(&hits).unwrap_or_default()
        };
        let _ = ctx.db.update_block(ctx.article_id, *gi, &text, "done");
        if !terms_json.is_empty() {
            let _ = ctx.db.update_block_terms(ctx.article_id, *gi, &terms_json);
        }
        let _ = ctx.channel.send(StreamEvent::Block { idx: *gi, text, terms: terms_json, format_warn: String::new() });
        out.push(Tagged { id: t.id, text: t.text.clone() });
    }
    if let Some((id, text)) = machine.partial() {
        if let Some((gi, _)) = items.get((id as usize).wrapping_sub(1)) {
            let _ = ctx.channel.send(StreamEvent::Partial { idx: *gi, text: prompt::unescape_protocol(&text) });
        }
    }
}



type ReqHandle = tauri::async_runtime::JoinHandle<Result<StreamStats>>;
type ReqRx = mpsc::UnboundedReceiver<SsePayload>;

/// 首字超时并发重发(F11)。返回 (胜者通道, 胜者任务, 胜者首个载荷, 胜者是否为重发)。
/// - 不启用或 A 在 HEDGE_AFTER_MS 内有输出 / 结束:直接用 A;
/// - 超时则调 spawn_b 再发一个,谁先出载荷用谁并中止另一个;一方无输出就结束(出错)时继续等另一方,
///   都结束则返回 A(其错误由调用方照常处理)。
async fn race_first_payload<F>(mut rx_a: ReqRx, handle_a: ReqHandle, enabled: bool, after_ms: u64, spawn_b: F) -> (ReqRx, ReqHandle, Option<SsePayload>, bool)
where
    F: FnOnce() -> Option<(ReqRx, ReqHandle)>,
{
    if !enabled {
        return (rx_a, handle_a, None, false);
    }
    let timeout = tokio::time::sleep(std::time::Duration::from_millis(after_ms));
    tokio::select! {
        m = rx_a.recv() => return (rx_a, handle_a, m, false),
        _ = timeout => {}
    }
    let Some((mut rx_b, handle_b)) = spawn_b() else {
        return (rx_a, handle_a, None, false);
    };
    let (mut a_open, mut b_open) = (true, true);
    loop {
        tokio::select! {
            m = rx_a.recv(), if a_open => match m {
                Some(p) => { handle_b.abort(); return (rx_a, handle_a, Some(p), false); }
                None => a_open = false,
            },
            m = rx_b.recv(), if b_open => match m {
                Some(p) => { handle_a.abort(); return (rx_b, handle_b, Some(p), true); }
                None => b_open = false,
            },
        }
        if !a_open && !b_open {
            handle_b.abort();
            return (rx_a, handle_a, None, false);
        }
    }
}

/// 把 provider 内以其自身发出时刻为零点的计时平移 offset_ms(重发胜出时对齐到本次请求起点)
fn shift_stats(mut s: StreamStats, offset_ms: i64) -> StreamStats {
    if offset_ms != 0 {
        for f in [&mut s.headers_ms, &mut s.first_byte_ms, &mut s.first_reasoning_ms, &mut s.first_content_ms] {
            if let Some(v) = f.as_mut() {
                *v += offset_ms;
            }
        }
    }
    s
}

/// 一次请求最终入库的 token 数
#[derive(Debug, PartialEq)]
struct ResolvedUsage {
    prompt: i64,
    completion: i64,
    reasoning: i64,
    estimated: bool,
}

/// 服务商报了 usage 就用它;一个都没报但确有产出(正文或思考)时按字数估算(验收 F10:
/// 流被取消、usage chunk 缺失、流中途出错时 usage_log 曾记成 0 token)。
fn resolve_usage(stats: &StreamStats, prompt_est: i64, raw: &str) -> ResolvedUsage {
    let produced = !raw.is_empty() || stats.reasoning_chars > 0;
    if stats.prompt_tokens > 0 || stats.completion_tokens > 0 || !produced {
        return ResolvedUsage {
            prompt: stats.prompt_tokens,
            completion: stats.completion_tokens,
            reasoning: stats.reasoning_tokens,
            estimated: false,
        };
    }
    // 思考文本语种未知,按 0.5 token/字估
    let reasoning = (stats.reasoning_chars + 1) / 2;
    ResolvedUsage {
        prompt: prompt_est,
        completion: providers::estimate_tokens(raw) + reasoning,
        reasoning,
        estimated: true,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn joined_translation_restores_plain_text() {
        let blk = |trans: &str, src: &str, sep: &str| BlockRow {
            idx: 0, kind: "paragraph".into(), src: src.into(), trans: trans.into(), status: "done".into(),
            terms: String::new(), group: None, sep: sep.into(), format_warn: String::new(),
        };
        // 纯文本:行尾硬换行 `\\` 与行首转义去掉;未译块回落原文;块间用原文分隔
        let blocks = vec![blk("第一行\\\n第二行", "a", ""), blk("\\# 不是标题", "b", "\n\n"), blk("1\\. 不是列表", "c", "\n"), blk("", "原样", "")];
        assert_eq!(super::joined_translation("plain", &blocks), "第一行\n第二行\n\n# 不是标题\n1. 不是列表\n\n原样");
        // Markdown 文章原样拼回
        assert_eq!(super::joined_translation("paste", &blocks[..2]), "第一行\\\n第二行\n\n\\# 不是标题");
    }

    use super::*;

    fn rules(pairs: &[(&str, &str)]) -> Vec<(regex::Regex, String, String)> {
        pairs
            .iter()
            .map(|(t, tr)| (regex::Regex::new(&format!(r"(?i)\b{}\b", regex::escape(t))).unwrap(), t.to_string(), tr.to_string()))
            .collect()
    }

    #[test]
    fn term_replace_whole_word_case_insensitive() {
        let r = rules(&[("hydration", "水合")]);
        let (out, hits) = apply_terms("webview 的水合延迟。Hydration of the webview is deferred.", &r);
        assert_eq!(hits.len(), 1);
        assert_eq!(out, "webview 的水合延迟。水合 of the webview is deferred.");
    }

    #[test]
    fn term_replace_no_false_positive_on_substring() {
        let r = rules(&[("web", "网页")]);
        // webview 不应被 web 规则误伤(全词匹配,子串不命中)
        let (out, hits) = apply_terms("the webview runs", &r);
        assert!(hits.is_empty());
        assert_eq!(out, "the webview runs");
    }

    #[test]
    fn term_replace_multiple_rules() {
        let r = rules(&[("hydration", "水合"), ("webview", "webview")]);
        let (_, hits) = apply_terms("hydration in webview", &r);
        assert_eq!(hits.len(), 2);
    }

    #[test]
    fn term_replace_skips_inline_code_span() {
        let r = rules(&[("rust", "铁锈语言")]);
        let (out, hits) = apply_terms("输入 `rust` 后,rust 继续运行", &r);
        // 代码 span 内原样保留,span 外正常替换
        assert!(out.contains("`rust`"));
        assert!(out.contains("铁锈语言 继续运行"));
        assert_eq!(hits.len(), 1);
    }

    #[test]
    fn term_replace_skips_fenced_code_block() {
        let r = rules(&[("cargo", "货舱")]);
        let text = "前缀 cargo。\n```\ncargo build\ncargo test\n```\n后缀 cargo。";
        let (out, hits) = apply_terms(text, &r);
        assert!(out.contains("```\ncargo build\ncargo test\n```"));
        assert!(out.contains("前缀 货舱。"));
        assert!(out.contains("后缀 货舱。"));
        assert_eq!(hits.len(), 1); // 同术语跨段去重
    }

    #[test]
    fn term_replace_unclosed_backtick_is_plain() {
        let r = rules(&[("rust", "铁锈语言")]);
        let (out, _) = apply_terms("未闭合 `rust 依然替换", &r);
        assert_eq!(out, "未闭合 `铁锈语言 依然替换");
    }

    // ---------- F10:服务商没报 usage 时估算 ----------

    #[test]
    fn usage_reported_by_provider_is_kept() {
        let stats = StreamStats { prompt_tokens: 120, completion_tokens: 40, reasoning_tokens: 5, ..Default::default() };
        let u = resolve_usage(&stats, 999, "anything");
        assert_eq!(u, ResolvedUsage { prompt: 120, completion: 40, reasoning: 5, estimated: false });
    }

    #[test]
    fn missing_usage_with_output_is_estimated() {
        // 取消 / usage chunk 缺失:有正文但 0 token
        let stats = StreamStats { first_content_ms: Some(300), ..Default::default() };
        let raw = "<t id=\"1\">你好世界</t>"; // 13 ASCII + 4 CJK → (39 + 24 + 9) / 10 = 7
        let u = resolve_usage(&stats, 250, raw);
        assert_eq!(u, ResolvedUsage { prompt: 250, completion: 7, reasoning: 0, estimated: true });
    }

    #[test]
    fn missing_usage_with_only_thinking_is_estimated() {
        let stats = StreamStats { reasoning_chars: 101, ..Default::default() };
        let u = resolve_usage(&stats, 80, "");
        assert_eq!(u, ResolvedUsage { prompt: 80, completion: 51, reasoning: 51, estimated: true });
    }

    #[test]
    fn nothing_produced_stays_zero() {
        // 连接即失败 / 尚未产出就被顶替:不估算,record_usage 会跳过入库
        let u = resolve_usage(&StreamStats::default(), 300, "");
        assert_eq!(u, ResolvedUsage { prompt: 0, completion: 0, reasoning: 0, estimated: false });
    }


    // ---------- F11:首字超时并发重发 ----------

    /// 模拟一个请求:等 delay_ms 后发出一个载荷(None = 不发,直接以 ok 结束;Some(None) 永不输出)
    fn fake_req(delay_ms: u64, payload: Option<&str>, ok: bool) -> (ReqRx, ReqHandle) {
        let (tx, rx) = mpsc::unbounded_channel();
        let payload = payload.map(|s| s.to_string());
        let handle = tauri::async_runtime::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            if let Some(p) = payload {
                let _ = tx.send(SsePayload::Delta(p));
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            if ok { Ok(StreamStats::default()) } else { Err(anyhow!("upstream 500")) }
        });
        (rx, handle)
    }

    fn first_text(p: &Option<SsePayload>) -> Option<String> {
        match p {
            Some(SsePayload::Delta(d)) => Some(d.clone()),
            _ => None,
        }
    }

    #[test]
    fn hedge_disabled_keeps_first_request() {
        tauri::async_runtime::block_on(async {
            let (rx, h) = fake_req(10, Some("a"), true);
            let (_rx, _h, first, hedged) = race_first_payload(rx, h, false, 20, || panic!("不应重发")).await;
            assert_eq!((first, hedged), (None, false)); // 未启用:不预读载荷,原样交回
        });
    }

    #[test]
    fn fast_first_request_never_hedges() {
        tauri::async_runtime::block_on(async {
            let (rx, h) = fake_req(5, Some("a"), true);
            let (_rx, _h, first, hedged) = race_first_payload(rx, h, true, 200, || panic!("不应重发")).await;
            assert_eq!((first_text(&first), hedged), (Some("a".into()), false));
        });
    }

    #[test]
    fn slow_first_request_is_beaten_by_hedge() {
        tauri::async_runtime::block_on(async {
            let (rx, h) = fake_req(2_000, Some("a"), true);
            let (_rx, _h, first, hedged) = race_first_payload(rx, h, true, 30, || Some(fake_req(10, Some("b"), true))).await;
            assert_eq!((first_text(&first), hedged), (Some("b".into()), true));
        });
    }

    #[test]
    fn failed_first_request_falls_through_to_hedge() {
        tauri::async_runtime::block_on(async {
            // A 超时后才出错结束(无输出),B 稍后出字 → 用 B
            let (rx, h) = fake_req(50, None, false);
            let (_rx, _h, first, hedged) = race_first_payload(rx, h, true, 20, || Some(fake_req(80, Some("b"), true))).await;
            assert_eq!((first_text(&first), hedged), (Some("b".into()), true));
        });
    }

    #[test]
    fn error_before_timeout_is_returned_without_hedge() {
        tauri::async_runtime::block_on(async {
            let (rx, h) = fake_req(5, None, false);
            let (_rx, h, first, hedged) = race_first_payload(rx, h, true, 200, || panic!("不应重发")).await;
            assert_eq!((first_text(&first), hedged), (None, false));
            assert!(h.await.unwrap().is_err()); // 错误照常交给调用方
        });
    }

    #[test]
    fn shift_stats_moves_timings_only() {
        let s = StreamStats { first_content_ms: Some(300), first_byte_ms: Some(250), prompt_tokens: 9, ..Default::default() };
        let t = shift_stats(s, 4000);
        assert_eq!((t.first_content_ms, t.first_byte_ms, t.first_reasoning_ms, t.prompt_tokens), (Some(4300), Some(4250), None, 9));
    }

    #[test]
    fn hedge_off_for_ollama_and_opt_out() {
        assert!(providers::hedge_enabled("openai_compatible", "{}"));
        assert!(!providers::hedge_enabled("openai_compatible", r#"{"hedge":false}"#));
        assert!(!providers::hedge_enabled("ollama", "{}"));
    }

}
