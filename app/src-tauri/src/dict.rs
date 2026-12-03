// 查词链(工单 13 实测定案,v0.7 改为可配置来源):按 prefs.dict_sources 顺序逐级查,
// 默认 有道 jsonapi → dictionaryapi.dev → 模型兜底;查词卡也可指定单一来源重查。
// 缓存:按 (词, 来源) 存归一化卡片(1~3KB);词典命中永不过期,模型 / 机翻 7 天,未收录负缓存 24h。
// 任何一级网络错误都视为该级 miss,直落下一级,不向用户抛词典网络错误。
// 词形还原(lemma.rs):有道义项自带「（run 的现在分词）」→ 默认展示词头卡;未收录时按规则候选再查。
use crate::db::{Db, ProviderRow};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::Semaphore;

pub const SCHEMA_VERSION: u32 = 2;
const MISS_TTL_SECS: i64 = 24 * 3600;
/// 模型 / 机翻给出的卡片不是权威词典:7 天后重查(网络抖动时落到模型的结果不应永久钉住)
const SOFT_TTL_SECS: i64 = 7 * 24 * 3600;
/// 未收录时最多再查几个词形候选
const MAX_LEMMA_TRIES: usize = 3;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Sense {
    pub pos: String,
    pub gloss: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Example {
    pub en: String,
    pub zh: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct DictCard {
    pub schema_version: u32,
    pub source: String, // youdao | bing | dictapi | mt | model | miss
    /// 这张卡对应的词头(词形还原后可能与点击的词不同)
    #[serde(default)]
    pub word: String,
    /// 点击的原词形(与 word 不同时才有,如 running → word=run)
    #[serde(default)]
    pub surface: String,
    /// 卡片仍是原词形、但词典表明它是某词的变形:建议的词头(查词卡上给「原形」入口)
    #[serde(default)]
    pub lemma_hint: String,
    /// 机器翻译给出的一句译文(mt 来源 / 补充)
    #[serde(default)]
    pub mt: String,
    pub phonetic_us: String,
    pub phonetic_uk: String,
    pub senses: Vec<Sense>,
    pub web_trans: Vec<String>,
    pub examples: Vec<Example>,
    pub audio: String,
}

impl DictCard {
    fn miss() -> Self {
        DictCard { schema_version: SCHEMA_VERSION, source: "miss".into(), ..Default::default() }
    }
    pub fn is_miss(&self) -> bool {
        self.source == "miss"
    }
    /// 权威词典来源(命中永不过期;词形还原只认这些来源的命中)
    pub fn is_dictionary(&self) -> bool {
        matches!(self.source.as_str(), "youdao" | "bing" | "dictapi")
    }
}

/// 发音地址(有道 dictvoice;词组含空格等需转义)
pub fn audio_url(word: &str) -> String {
    reqwest::Url::parse_with_params("https://dict.youdao.com/dictvoice", &[("type", "0"), ("audio", word)])
        .map(|u| u.to_string())
        .unwrap_or_default()
}

fn client() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3)) // 黑洞路由保护,离线秒级落 Provider
            .timeout(Duration::from_secs(8))
            .gzip(true) // 有道 614KB → 1.7KB,必开
            .user_agent("yidu/0.1")
            .build()
            .expect("dict client")
    })
}

fn gate() -> &'static Semaphore {
    static S: OnceLock<Semaphore> = OnceLock::new();
    S.get_or_init(|| Semaphore::new(4)) // 并发限流,不做爬虫式压力
}

/// as_str 兼容:有道的 l.i 字段可能是 string 或数组
fn val_strings(v: &serde_json::Value) -> Vec<String> {
    match v {
        serde_json::Value::String(s) => vec![s.clone()],
        serde_json::Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
        _ => vec![],
    }
}

// ---------- 有道 jsonapi ----------

async fn youdao(word: &str) -> Result<Option<DictCard>> {
    let _permit = gate().acquire().await?;
    let resp = client()
        .get("https://dict.youdao.com/jsonapi")
        .query(&[("q", word)])
        .send()
        .await?;
    if !resp.status().is_success() {
        anyhow::bail!("有道 HTTP {}", resp.status()); // 有道未收录也回 200 空壳,非 200 都是服务异常
    }
    let v: serde_json::Value = resp.json().await?;
    Ok(parse_youdao(&v, word))
}

fn parse_youdao(v: &serde_json::Value, word: &str) -> Option<DictCard> {
    let mut card = DictCard { schema_version: SCHEMA_VERSION, source: "youdao".into(), ..Default::default() };
    // 音标 + 双语言义
    if let Some(ec) = v.pointer("/ec/word/0") {
        card.phonetic_us = ec.get("usphone").and_then(|x| x.as_str()).unwrap_or("").to_string();
        card.phonetic_uk = ec.get("ukphone").and_then(|x| x.as_str()).unwrap_or("").to_string();
        if let Some(trs) = ec.get("trs").and_then(|t| t.as_array()) {
            for tr in trs.iter().take(8) {
                // 义项串内嵌词性:"v. 携带,拿走;…"
                let items = val_strings(&tr["tr"]["l"]["i"]);
                for it in items {
                    let (pos, gloss) = split_pos(&it);
                    if !gloss.is_empty() {
                        card.senses.push(Sense { pos: pos.to_string(), gloss: gloss.to_string() });
                    }
                }
            }
        }
    }
    // 网络释义(生僻词回落)
    if let Some(list) = v.pointer("/web_trans/web-translation/0/trans").and_then(|t| t.as_array()) {
        for t in list.iter().take(5) {
            if let Some(s) = t.get("value").and_then(|x| x.as_str()) {
                if !s.is_empty() {
                    card.web_trans.push(s.to_string());
                }
            }
        }
    }
    // 双语例句
    if let Some(pairs) = v.pointer("/blng_sents_part/sentence-pair").and_then(|p| p.as_array()) {
        for p in pairs.iter().take(4) {
            let en = p.get("sentence").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let zh = p.get("sentence-translation").and_then(|x| x.as_str()).unwrap_or("").to_string();
            if !en.is_empty() {
                card.examples.push(Example { en, zh });
            }
        }
    }
    if card.senses.is_empty() && card.web_trans.is_empty() {
        return None; // 未收录(149B 空壳 / isHasSimpleDict=0)
    }
    card.audio = audio_url(word);
    Some(card)
}

/// "v. 携带" → ("v", "携带");无词性前缀则 ("", 原文)
fn split_pos(s: &str) -> (&str, &str) {
    let t = s.trim();
    for pos in ["v.", "n.", "adj.", "adv.", "vt.", "vi.", "prep.", "conj.", "pron.", "interj.", "num.", "art."] {
        if let Some(rest) = t.strip_prefix(pos) {
            return (pos.trim_end_matches('.'), rest.trim());
        }
    }
    ("", t)
}

// ---------- dictionaryapi.dev ----------

async fn dictapi(word: &str) -> Result<Option<DictCard>> {
    let _permit = gate().acquire().await?;
    let mut url = reqwest::Url::parse("https://api.dictionaryapi.dev/api/v2/entries/en/")?;
    url.path_segments_mut().map_err(|_| anyhow::anyhow!("bad url"))?.pop_if_empty().push(word);
    let resp = client().get(url).send().await?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None); // 404 = 未收录
    }
    if !resp.status().is_success() {
        anyhow::bail!("dictionaryapi HTTP {}", resp.status());
    }
    let v: serde_json::Value = resp.json().await?;
    Ok(parse_dictapi(&v))
}

fn parse_dictapi(v: &serde_json::Value) -> Option<DictCard> {
    let first = v.as_array()?.first()?;
    let word = first.get("word").and_then(|x| x.as_str())?;
    let mut card = DictCard { schema_version: SCHEMA_VERSION, source: "dictapi".into(), ..Default::default() };
    card.phonetic_us = first.get("phonetic").and_then(|x| x.as_str()).unwrap_or("").trim_matches('/').to_string();
    if let Some(phs) = first.get("phonetics").and_then(|p| p.as_array()) {
        for p in phs {
            let t = p.get("text").and_then(|x| x.as_str()).unwrap_or("").trim_matches('/');
            if !t.is_empty() && card.phonetic_us.is_empty() {
                card.phonetic_us = t.to_string();
            }
            if let Some(a) = p.get("audio").and_then(|x| x.as_str()) {
                if !a.is_empty() && card.audio.is_empty() {
                    card.audio = a.to_string();
                }
            }
        }
    }
    if card.audio.is_empty() {
        card.audio = audio_url(word);
    }
    if let Some(ms) = first.get("meanings").and_then(|m| m.as_array()) {
        for m in ms.iter().take(6) {
            let pos = m.get("partOfSpeech").and_then(|x| x.as_str()).unwrap_or("").to_string();
            if let Some(defs) = m.get("definitions").and_then(|d| d.as_array()) {
                for d in defs.iter().take(2) {
                    let gloss = d.get("definition").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    if !gloss.is_empty() {
                        card.senses.push(Sense { pos: pos.clone(), gloss });
                    }
                    if let Some(ex) = d.get("example").and_then(|x| x.as_str()) {
                        if card.examples.len() < 4 && !ex.is_empty() {
                            card.examples.push(Example { en: ex.to_string(), zh: String::new() });
                        }
                    }
                }
            }
        }
    }
    if card.senses.is_empty() {
        return None;
    }
    Some(card)
}

// ---------- 必应词典(cn.bing.com,国内直连) ----------
// 必应词典网页(research/14 §2.2 实测):v6 JSON 接口已下线(403 Disabled),改抓 /dict/search 页面的 .qdef 区块。
// 固定带 setlang=zh-hans(标签才是中文);命中 = 有 .qdef,未收录 = 只有 .no_results,两者都没有 = 改版 → 报错不缓存。

const BING_URL: &str = "https://cn.bing.com/dict/search";

async fn bing(word: &str) -> Result<Option<DictCard>> {
    let _permit = gate().acquire().await?;
    let resp = client()
        .get(BING_URL)
        .query(&[("q", word), ("mkt", "zh-cn"), ("setlang", "zh-hans")])
        .header("Accept-Language", "zh-CN,zh;q=0.9")
        .send()
        .await?;
    if !resp.status().is_success() {
        anyhow::bail!("必应词典 HTTP {}", resp.status());
    }
    parse_bing_html(&resp.text().await?)
}

fn html_text(s: &str) -> String {
    static TAG: OnceLock<regex::Regex> = OnceLock::new();
    let tag = TAG.get_or_init(|| regex::Regex::new(r"<[^>]*>").expect("内置正则"));
    tag.replace_all(s, "")
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
        .trim()
        .to_string()
}

fn bing_re(i: usize) -> &'static regex::Regex {
    static R: OnceLock<Vec<regex::Regex>> = OnceLock::new();
    &R.get_or_init(|| {
        [
            r#"id="headword"[^>]*>\s*<h1>\s*<strong>([^<]*)</strong>"#,
            r#"class="hd_prUS[^"]*">([^<]*)<"#,
            r#"class="hd_pr(?:\s[^"]*)?">([^<]*)<"#,
            r#"<a [^>]*id="bigaud_us"[^>]*>"#,
            r#"data-mp3link="([^"]+)""#,
            r#"(?s)<li>\s*<span class="pos( web)?">([^<]*)</span>(.*?)</li>"#,
            r"\[([^\]]*)\]",
        ]
        .iter()
        .map(|p| regex::Regex::new(p).expect("内置正则"))
        .collect()
    })[i]
}

/// Ok(None) = 未收录;Err = 页面结构认不出(改版 / 被拦截),不写负缓存
fn parse_bing_html(html: &str) -> Result<Option<DictCard>> {
    let Some(start) = html.find(r#"class="qdef""#) else {
        if html.contains(r#"class="no_results""#) {
            return Ok(None);
        }
        anyhow::bail!("必应词典页面结构无法识别");
    };
    let q = &html[start..];
    let mut card = DictCard { schema_version: SCHEMA_VERSION, source: "bing".into(), ..Default::default() };
    card.word = bing_re(0).captures(q).map(|c| html_text(&c[1])).unwrap_or_default();
    let ipa = |i: usize| {
        bing_re(i)
            .captures(q)
            .and_then(|c| bing_re(6).captures(&html_text(&c[1])).map(|m| m[1].trim().to_string()))
            .unwrap_or_default()
    };
    card.phonetic_us = ipa(1);
    card.phonetic_uk = ipa(2);
    if let Some(a) = bing_re(3).find(q).and_then(|t| bing_re(4).captures(t.as_str()).map(|c| c[1].replace("&amp;", "&"))) {
        card.audio = format!("https://cn.bing.com{a}");
    }
    // 义项列表 = .qdef 里第一个 <ul>
    let senses = q.find("<ul>").and_then(|u| q[u..].find("</ul>").map(|e| &q[u..u + e])).unwrap_or("");
    for c in bing_re(5).captures_iter(senses) {
        let text = html_text(&c[3]);
        if text.is_empty() {
            continue;
        }
        if c.get(1).is_some() {
            card.web_trans.extend(text.split('；').map(str::trim).filter(|t| !t.is_empty()).map(String::from).take(5));
        } else {
            card.senses.push(Sense { pos: html_text(&c[2]).trim_end_matches('.').to_string(), gloss: text });
        }
    }
    if card.senses.is_empty() && card.web_trans.is_empty() {
        return Ok(None);
    }
    Ok(Some(card))
}

// ---------- 机器翻译(微软 / Google / DeepL) ----------
// 用使用中的机翻引擎;使用中的是大模型就找已配置的第一个机翻引擎;都没有就用免密钥的微软翻译。

async fn mt_lookup(db: &Db, word: &str, native: &str) -> Result<Option<DictCard>> {
    let rows = db.list_providers(&|_| false).unwrap_or_default();
    let row = rows
        .iter()
        .find(|r| r.is_active && crate::mt::is_mt(&r.kind))
        .or_else(|| rows.iter().find(|r| crate::mt::is_mt(&r.kind)))
        .cloned();
    let engine: Box<dyn crate::mt::MtEngine> = match row {
        Some(r) => tauri::async_runtime::spawn_blocking(move || crate::mt::build(&r)).await.map_err(|e| anyhow::anyhow!("{e}"))??,
        None => Box::new(crate::mt::microsoft::Microsoft::new("free", "", None, String::new())),
    };
    let mut card = match engine.lookup_word(word, native).await? {
        Some(c) => c,
        None => return Ok(None),
    };
    card.schema_version = SCHEMA_VERSION;
    card.source = "mt".into();
    card.audio = audio_url(word);
    Ok(Some(card))
}

// ---------- Provider 兜底 ----------

fn native_name(code: &str) -> &'static str {
    match code {
        "en" => "English",
        "ja" => "Japanese",
        "ko" => "Korean",
        "fr" => "French",
        "de" => "German",
        "es" => "Spanish",
        "ru" => "Russian",
        _ => "Simplified Chinese",
    }
}

async fn provider_fallback(word: &str, row: &ProviderRow, native: &str) -> Result<Option<DictCard>> {
    let provider = crate::providers::build(row)?;
    let system: String = if native == "zh" {
        "你是英汉词典。用户给一个英文单词,你输出一个 JSON 对象(不要输出其他任何文字):\
                  {\"phonetic_us\":\"美式音标\",\"phonetic_uk\":\"英式音标\",\
                  \"senses\":[{\"pos\":\"词性缩写\",\"gloss\":\"中文释义\"}](最多4条),\
                  \"examples\":[{\"en\":\"英文例句\",\"zh\":\"中文翻译\"}](最多2条)}"
            .to_string()
    } else {
        let lang = native_name(native);
        format!(
            "You are an English dictionary for {lang} speakers. Given one English word, output only a JSON object: \
             {{\"phonetic_us\":\"US IPA\",\"phonetic_uk\":\"UK IPA\",\"senses\":[{{\"pos\":\"part of speech abbreviation\",\"gloss\":\"meaning in {lang}\"}}] (at most 4), \
             \"examples\":[{{\"en\":\"English example\",\"zh\":\"its {lang} translation\"}}] (at most 2)}}"
        )
    };
    let user = word.to_string();
    // 非流式:收集全部 delta 拼接
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let handle = tauri::async_runtime::spawn(async move {
        provider.stream_chat(&system, &[], &user, tx, std::sync::Arc::new(|| false)).await
    });
    let mut raw = String::new();
    while let Some(p) = rx.recv().await {
        if let crate::sse::SsePayload::Delta(d) = p {
            raw.push_str(&d);
        }
    }
    let _ = handle.await?;
    let json = extract_json(&raw);
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&json) {
        let mut card = DictCard { schema_version: SCHEMA_VERSION, source: "model".into(), ..Default::default() };
        card.phonetic_us = v.get("phonetic_us").and_then(|x| x.as_str()).unwrap_or("").trim_matches('/').to_string();
        card.phonetic_uk = v.get("phonetic_uk").and_then(|x| x.as_str()).unwrap_or("").trim_matches('/').to_string();
        if let Some(ss) = v.get("senses").and_then(|x| x.as_array()) {
            for s in ss.iter().take(4) {
                card.senses.push(Sense {
                    pos: s.get("pos").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    gloss: s.get("gloss").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                });
            }
        }
        if let Some(es) = v.get("examples").and_then(|x| x.as_array()) {
            for e in es.iter().take(2) {
                card.examples.push(Example {
                    en: e.get("en").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    zh: e.get("zh").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                });
            }
        }
        if !card.senses.is_empty() {
            card.audio = audio_url(word);
            return Ok(Some(card));
        }
    }
    Ok(None)
}

/// 宽松提取:模型可能包裹 ```json 围栏或前后缀
fn extract_json(raw: &str) -> String {
    let s = raw.trim();
    let s = s.strip_prefix("```json").or_else(|| s.strip_prefix("```")).unwrap_or(s);
    let s = s.strip_suffix("```").unwrap_or(s);
    let start = s.find('{').unwrap_or(0);
    let end = s.rfind('}').map(|i| i + 1).unwrap_or(s.len());
    s[start..end].to_string()
}

// ---------- 真链路集成测试(显式跑:cargo test -- --ignored) ----------

#[cfg(test)]
mod integration {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

    fn test_db() -> Db {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, AtomicOrdering::SeqCst);
        let dir = std::env::temp_dir().join(format!("yidu-dict-test-{}-{}", std::process::id(), n));
        std::fs::create_dir_all(&dir).unwrap();
        crate::db::open_path(&dir.join("t.db")).unwrap()
    }

    /// 真网络:有道主接口(工单 13 实测过的词)
    #[tokio::test]
    #[ignore = "需要网络,显式跑"]
    async fn real_youdao_hit() {
        let card = lookup(&test_db(), "hydration", None, false).await.unwrap();
        assert_ne!(card.source, "miss", "hydration 应被有道/词典命中,得到 {:?}", card.source);
        assert!(!card.senses.is_empty() || !card.web_trans.is_empty());
        // 二次查询应命中缓存(来源不变)
        let again = lookup(&test_db(), "hydration", None, false).await.unwrap();
        assert_eq!(card.source, again.source);
    }

    /// 真网络:必应词典与免密钥微软翻译(M0 实测前的接口形状以此校验)
    #[tokio::test]
    #[ignore = "需要网络,显式跑"]
    async fn real_bing_and_mt() {
        let db = test_db();
        let b = query_source(&db, "take", "bing", "zh").await;
        assert!(b.is_some_and(|c| !c.senses.is_empty()), "必应词典应命中 take");
        let m = query_source(&db, "run", "mt", "zh").await;
        assert!(m.is_some_and(|c| !c.senses.is_empty() || !c.mt.is_empty()), "微软翻译应给出 run 的译法");
    }

    /// 真网络:生僻词 webview → 有道 web_trans 回落
    #[tokio::test]
    #[ignore = "需要网络,显式跑"]
    async fn real_webview_web_trans() {
        let card = lookup(&test_db(), "webview", None, false).await.unwrap();
        assert!(
            card.source == "youdao" || card.source == "dictapi" || card.source == "model",
            "webview 应命中某级(实际 {})", card.source
        );
    }
}

// ---------- 链路编排 ----------

/// 全部来源(设置页可排序 / 勾选);bing / mt 在对应实现接入后生效
pub const ALL_SOURCES: &[&str] = &["youdao", "bing", "dictapi", "mt", "model"];
pub const DEFAULT_SOURCES: &str = "youdao,bing,dictapi,mt,model";

/// 用户配置的来源顺序(app_state.dict_sources;兼容旧开关 dict_fallback=0 → 去掉 model)
pub fn configured_sources(db: &Db) -> Vec<String> {
    let raw = db.get_state("dict_sources").ok().flatten();
    let mut v: Vec<String> = raw
        .as_deref()
        .unwrap_or(DEFAULT_SOURCES)
        .split(',')
        .map(|x| x.trim().to_string())
        .filter(|x| ALL_SOURCES.contains(&x.as_str()))
        .collect();
    if raw.is_none() && db.get_state("dict_fallback").ok().flatten().as_deref() == Some("0") {
        v.retain(|x| x != "model");
    }
    v
}

/// 来源能否服务当前母语:有道 / 必应中文站只出中文释义
fn serves_native(source: &str, native: &str) -> bool {
    match source {
        "youdao" | "bing" => native == "zh",
        _ => true,
    }
}

/// 单一来源查一次(先缓存,后网络);None = 该来源没有结果(含网络错误)
async fn query_source(db: &Db, word: &str, source: &str, native: &str) -> Option<DictCard> {
    // 模型 / 机翻的释义语言跟着母语走:母语不是中文时缓存键带上语言,改母语后不会读到旧语言的卡
    let key = if native == "zh" || !matches!(source, "mt" | "model") { source.to_string() } else { format!("{source}:{native}") };
    let source_key = key.as_str();
    if let Ok(Some((payload, fetched))) = db.get_dict(word, source_key) {
        if let Ok(card) = serde_json::from_str::<DictCard>(&payload) {
            if card.schema_version == SCHEMA_VERSION {
                let age = crate::db::now() - fetched;
                let fresh = if card.is_miss() { age < MISS_TTL_SECS } else if card.is_dictionary() { true } else { age < SOFT_TTL_SECS };
                if fresh {
                    return (!card.is_miss()).then_some(card);
                }
            }
        }
    }
    // Err = 网络 / 服务错误:不写负缓存(离线时不能把词钉成「未收录」24h);Ok(None) = 该来源确实没有
    let got: Result<Option<DictCard>> = match source {
        "youdao" => youdao(word).await,
        "bing" => bing(word).await,
        "dictapi" => dictapi(word).await,
        "mt" => mt_lookup(db, word, native).await,
        "model" => match llm_row(db) {
            Some(row) => provider_fallback(word, &row, native).await,
            None => return None, // 没有可用的模型:不写负缓存(配好模型后应能立即查)
        },
        _ => return None,
    };
    match got {
        Ok(Some(mut card)) => {
            card.word = word.to_string();
            let _ = db.set_dict(word, source_key, &card);
            Some(card)
        }
        Ok(None) => {
            let _ = db.set_dict(word, source_key, &DictCard::miss());
            None
        }
        Err(_) => None,
    }
}

/// 模型兜底用的 Provider:当前使用中的是大模型就用它(机翻引擎不能出词典结构)
fn llm_row(db: &Db) -> Option<ProviderRow> {
    db.active_provider().ok().flatten().filter(|r| crate::providers::is_llm(&r.kind))
}

/// 按来源链查;allow_soft=false 时跳过模型 / 机翻(词形候选确认只认词典)
async fn query_chain(db: &Db, word: &str, sources: &[String], native: &str, allow_soft: bool) -> DictCard {
    for src in sources {
        if !serves_native(src, native) || (!allow_soft && matches!(src.as_str(), "model" | "mt")) {
            continue;
        }
        if let Some(card) = query_source(db, word, src, native).await {
            return card;
        }
    }
    DictCard { word: word.to_string(), ..DictCard::miss() }
}

fn normalize(word: &str) -> String {
    word.trim().replace('’', "'").to_lowercase()
}

/// 查词入口。
/// - source:None = 按配置的来源链;Some = 只查该来源(查词卡上切换来源)
/// - exact:true = 不做词形还原(用户在卡上点了「按原词形查」)
pub async fn lookup(db: &Db, word: &str, source: Option<&str>, exact: bool) -> Result<DictCard> {
    let surface = normalize(word);
    if surface.is_empty() {
        return Ok(DictCard::miss());
    }
    let native = crate::commands::load_prefs(db)
        .map(|p| crate::commands::effective_prefs(&p).native_lang)
        .unwrap_or_else(|_| "zh".into());
    let sources: Vec<String> = match source {
        Some(s) => vec![s.to_string()],
        None => configured_sources(db),
    };
    let mut card = query_chain(db, &surface, &sources, &native, true).await;
    if exact || surface.contains(' ') {
        return Ok(card);
    }

    // 1. 词典义项自己说明是某词的变形(有道「（go 的过去式）」)
    let glosses: Vec<&str> = card.senses.iter().map(|s| s.gloss.as_str()).collect();
    if let Some((lemma, dominant)) = crate::lemma::lemma_from_senses(&surface, &glosses) {
        if dominant {
            let lc = query_chain(db, &lemma, &sources, &native, false).await;
            if !lc.is_miss() {
                return Ok(DictCard { surface: surface.clone(), ..lc });
            }
        }
        card.lemma_hint = lemma;
        return Ok(card);
    }
    // 2. 词典没收录(或只有模型 / 机翻的猜测):按不规则表 + 后缀规则的候选再查词典
    if !card.is_dictionary() {
        for cand in crate::lemma::candidates(&surface).into_iter().take(MAX_LEMMA_TRIES) {
            let lc = query_chain(db, &cand, &sources, &native, false).await;
            if lc.is_dictionary() {
                return Ok(DictCard { surface: surface.clone(), ..lc });
            }
        }
    } else if let Some(l) = crate::lemma::irregular_lemma(&surface) {
        // 3. 词典有这个词形本身(left / found 也是独立的词):只给「原形」入口,不替用户切换
        card.lemma_hint = l;
    }
    Ok(card)
}

// ---------- 单测:解析器 ----------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn youdao_full_hit() {
        let v: serde_json::Value = serde_json::json!({
            "ec": {"word": [{"usphone": "teɪk", "ukphone": "teɪk",
                "trs": [{"tr": {"l": {"i": ["v. 拿,携带", "n. 收入"]}}}],
                "wfs": []}]},
            "web_trans": {"web-translation": [{"trans": [{"value": "采取"}]}]},
            "blng_sents_part": {"sentence-pair": [
                {"sentence": "Take it.", "sentence-translation": "拿着它。"}
            ]}
        });
        let card = parse_youdao(&v, "take").unwrap();
        assert_eq!(card.source, "youdao");
        assert_eq!(card.phonetic_us, "teɪk");
        assert_eq!(card.senses.len(), 2);
        assert_eq!(card.senses[0].pos, "v");
        assert_eq!(card.web_trans, vec!["采取".to_string()]);
        assert_eq!(card.examples[0].zh, "拿着它。");
    }

    #[test]
    fn youdao_web_only() {
        let v: serde_json::Value = serde_json::json!({
            "web_trans": {"web-translation": [{"trans": [{"value": "网络视图"}]}]},
            "meta": {"isHasSimpleDict": "0"}
        });
        let card = parse_youdao(&v, "webview").unwrap();
        assert!(card.senses.is_empty());
        assert_eq!(card.web_trans, vec!["网络视图".to_string()]);
    }

    #[test]
    fn youdao_miss_shell() {
        let v: serde_json::Value = serde_json::json!({"input": "zzxqv", "meta": {"isHasSimpleDict": "0"}});
        assert!(parse_youdao(&v, "zzxqv").is_none());
    }

    #[test]
    fn dictapi_parse() {
        let v: serde_json::Value = serde_json::json!([{
            "word": "hello", "phonetic": "/həˈləʊ/",
            "phonetics": [{"text": "/həˈləʊ/", "audio": ""}],
            "meanings": [{"partOfSpeech": "interjection",
                "definitions": [{"definition": "used as a greeting", "example": "Hello there!"}]}]
        }]);
        let card = parse_dictapi(&v).unwrap();
        assert_eq!(card.source, "dictapi");
        assert_eq!(card.phonetic_us, "həˈləʊ");
        assert_eq!(card.senses[0].pos, "interjection");
        assert_eq!(card.examples[0].en, "Hello there!");
    }

    #[test]
    fn bing_html_parse() {
        // 实测页面的 .qdef 片段(research/14-fixtures)
        let card = parse_bing_html(include_str!("fixtures/bing/running.html")).unwrap().unwrap();
        assert_eq!((card.source.as_str(), card.word.as_str()), ("bing", "running"));
        assert_eq!((card.phonetic_us.as_str(), card.phonetic_uk.as_str()), ("ˈrʌnɪŋ", "'rʌnɪŋ"));
        assert!(card.audio.starts_with("https://cn.bing.com/dict/mediamp3?blob=audio%2Ftom%2F"));
        let pos: Vec<&str> = card.senses.iter().map(|s| s.pos.as_str()).collect();
        assert_eq!(pos, ["n", "adj", "v"]);
        assert_eq!(card.senses[0].gloss, "跑；管理；操作；操纵");
        assert_eq!(card.senses[2].gloss, "“run”的现在分词");
        assert_eq!(card.web_trans, ["运行", "跑步", "奔跑"]);

        let went = parse_bing_html(include_str!("fixtures/bing/went.html")).unwrap().unwrap();
        let glosses: Vec<&str> = went.senses.iter().map(|s| s.gloss.as_str()).collect();
        assert_eq!(crate::lemma::lemma_from_senses("went", &glosses), Some(("go".to_string(), true)));

        let phrase = parse_bing_html(include_str!("fixtures/bing/look_up.html")).unwrap().unwrap();
        assert_eq!((phrase.word.as_str(), phrase.phonetic_us.as_str()), ("look up", ""));
        assert_eq!(phrase.senses[0].gloss, "查找；查阅；探望；看望");

        let web = parse_bing_html(include_str!("fixtures/bing/webview.html")).unwrap().unwrap();
        assert!(web.senses.is_empty() && web.audio.is_empty());
        assert_eq!(web.web_trans, ["网页", "网络视图", "网页视图"]);

        assert!(parse_bing_html(include_str!("fixtures/bing/take.html")).unwrap().is_some());
        assert!(parse_bing_html(include_str!("fixtures/bing/miss_zzxqvbn.html")).unwrap().is_none());
        assert!(parse_bing_html("<html>captcha</html>").is_err());
    }

    #[test]
    fn pos_splitting() {
        assert_eq!(split_pos("v. 携带,拿走"), ("v", "携带,拿走"));
        assert_eq!(split_pos("只是释义"), ("", "只是释义"));
    }

    #[test]
    fn json_extraction_tolerates_fences() {
        assert_eq!(extract_json("```json\n{\"a\":1}\n```"), "{\"a\":1}");
        assert_eq!(extract_json("前缀 {\"a\":1} 后缀"), "{\"a\":1}");
    }
}
