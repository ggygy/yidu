// Provider 层全在 Rust(工单 04):trait + OpenAiCompatible / Ollama 两实现。
// 回调式流接口:on_payload 逐载荷回调,is_cancelled 每网络块检查,实现内聚 SSE/NDJSON 差异。

pub mod ollama;
pub mod openai;
pub mod thinking;

use crate::db::ProviderRow;
use crate::sse::SsePayload;
use anyhow::{anyhow, Result};
use async_trait::async_trait;
use std::sync::Arc;
use std::time::Duration;

/// 取消旗标:task 侧构造 Arc<AtomicU64 比对> 的闭包传入
pub type CancelCheck = Arc<dyn Fn() -> bool + Send + Sync>;

#[derive(Debug, Default, Clone)]
pub struct StreamStats {
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    /// 思考 token(`usage.completion_tokens_details.reasoning_tokens`;Ollama 无)
    pub reasoning_tokens: i64,
    /// 输入中命中前缀缓存的 token(服务商不报 = 0)
    pub cached_tokens: i64,
    pub finish_reason: Option<String>,
    /// 计时埋点(§2.6.8,均为相对请求发出的毫秒):响应头 / 首字节 / 首 reasoning / 首正文
    pub headers_ms: Option<i64>,
    pub first_byte_ms: Option<i64>,
    pub first_reasoning_ms: Option<i64>,
    pub first_content_ms: Option<i64>,
    /// 本次请求探明「关思考字段不被支持」并已去字段重试 → 调用方写回 providers.extra
    pub thinking_unsupported: bool,
    /// 已收到的思考文本字数(服务商不报 usage 时用来估算思考 token)
    pub reasoning_chars: i64,
}

/// 服务商没报 usage(流被取消、usage chunk 缺失、流中途出错)时按字数估算 token(验收 F10)。
/// 经验口径:ASCII 约 0.3 token/字符,其余(中日韩等)约 0.6 token/字符,向上取整。只是近似,入库时标 estimated。
pub fn estimate_tokens(text: &str) -> i64 {
    let (mut ascii, mut other) = (0i64, 0i64);
    for c in text.chars() {
        if c.is_ascii() {
            ascii += 1;
        } else {
            other += 1;
        }
    }
    (ascii * 3 + other * 6 + 9) / 10
}

/// 流式请求计时器:send 前创建,载荷到达时打点
pub struct Timing {
    t0: std::time::Instant,
}

impl Timing {
    pub fn start() -> Self {
        Timing { t0: std::time::Instant::now() }
    }
    pub fn ms(&self) -> i64 {
        self.t0.elapsed().as_millis() as i64
    }
    /// 首次打点(已有值不覆盖)
    pub fn mark(&self, slot: &mut Option<i64>) {
        if slot.is_none() {
            *slot = Some(self.ms());
        }
    }
    /// 按载荷类型打点首 reasoning / 首正文
    pub fn observe(&self, p: &SsePayload, stats: &mut StreamStats) {
        match p {
            SsePayload::Delta(_) => self.mark(&mut stats.first_content_ms),
            SsePayload::Reasoning(r) => {
                self.mark(&mut stats.first_reasoning_ms);
                stats.reasoning_chars += r.chars().count() as i64;
            }
            _ => {}
        }
    }
}

#[async_trait]
pub trait Provider: Send + Sync {
    /// 流式对话:全部载荷(SsePayload)推入 tx;返回聚合统计。
    /// tx 断开(前端取消)或 cancel() 为真时应尽快收尾返回。
    /// history:此前的 (user, assistant) 轮次,按序置于本次 user 之前(连续对话模式:前缀不变 → 命中服务商缓存)
    async fn stream_chat(
        &self,
        system: &str,
        history: &[(String, String)],
        user: &str,
        tx: tokio::sync::mpsc::UnboundedSender<SsePayload>,
        cancel: CancelCheck,
    ) -> Result<StreamStats>;
    /// 1-token 连通测试,返回延迟毫秒
    async fn test_conn(&self) -> Result<u64>;
    /// 可用模型列表(OpenAI 兼容 GET /models;Ollama GET /api/tags)
    async fn list_models(&self) -> Result<Vec<String>>;
    /// 多模态转写(v0.4 OCR「模型」引擎):图片(base64 + mime)→ 图中文字(markdown)。非流式
    async fn transcribe_image(&self, image_b64: &str, mime: &str) -> Result<String>;
}

/// OCR 转写指令:只抄写,不翻译不解释(翻译由后续管线做)
pub const TRANSCRIBE_PROMPT: &str = "Transcribe all text in this image exactly as written, in natural reading order. \
Output only the transcription as Markdown: keep headings, lists, tables and code blocks where they are evident, \
and separate paragraphs with a blank line. Do not translate, summarize, explain or add anything. \
If the image contains no text, output nothing.";

/// 模型偶尔把整段转写包进 ```markdown 围栏:剥掉最外层
pub fn strip_outer_fence(s: &str) -> String {
    let t = s.trim();
    if let Some(rest) = t.strip_prefix("```") {
        if let Some(body_end) = rest.rfind("```") {
            let inner = &rest[..body_end];
            if !inner.contains("```") {
                if let Some(nl) = inner.find('\n') {
                    let lang = inner[..nl].trim();
                    if lang.is_empty() || lang.eq_ignore_ascii_case("markdown") || lang.eq_ignore_ascii_case("md") || lang.eq_ignore_ascii_case("text") {
                        return inner[nl + 1..].trim().to_string();
                    }
                }
            }
        }
    }
    t.to_string()
}

pub fn shared_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(600))
            .gzip(true)
            .build()
            .expect("构建 reqwest client 失败")
    })
}

/// 大模型类 Provider(能对话 / 出词典结构 / 识图);机翻引擎(mt::KINDS)不算
pub fn is_llm(kind: &str) -> bool {
    matches!(kind, "openai_compatible" | "ollama")
}

/// 是否缺密钥就不能用(OpenAI 兼容恒需;机翻引擎官方 API 模式需要)
pub fn requires_key(kind: &str, model: &str) -> bool {
    kind == "openai_compatible" || crate::mt::needs_key(kind, model)
}

/// 按配置构建 Provider;key 优先 dev 环境变量,否则 Keychain(不落库)
pub fn build(row: &ProviderRow) -> Result<Box<dyn Provider>> {
    build_with_key(row, crate::keychain::effective_key(row.id))
}

/// 用指定密钥构建(设置页「测试」用表单当前值,未保存的密钥也能测)
pub fn build_with_key(row: &ProviderRow, key: Option<String>) -> Result<Box<dyn Provider>> {
    match row.kind.as_str() {
        "openai_compatible" => Ok(Box::new(openai::OpenAiCompatible {
            base_url: row.base_url.clone(),
            model: row.model.clone(),
            api_key: key.unwrap_or_default(),
            thinking: thinking::param_for(row.id, &row.kind, &row.base_url, &row.model, &row.extra),
            provider_id: row.id,
            temperature: temperature_of(&row.extra),
        })),
        "ollama" => Ok(Box::new(ollama::Ollama {
            base_url: row.base_url.clone(),
            model: row.model.clone(),
            extra: row.extra.clone(),
            thinking: thinking::param_for(row.id, &row.kind, &row.base_url, &row.model, &row.extra),
            provider_id: row.id,
        })),
        k if crate::mt::is_mt(k) => Ok(Box::new(crate::mt::MtProvider(crate::mt::build_with_key(row, key)?))),
        other => Err(anyhow!("未知 provider 类型:{other}")),
    }
}

/// 流式 POST + 关思考兜底(§2.6.1/§2.6.4):
/// - 流式请求加 `Accept-Encoding: identity`,消除中间层因压缩攒包;
/// - body 注入 thinking 字段;400 且错误体提及该字段 → 先试降级值(reasoning_effort none→low),
///   再去字段重试一次,并标记该 provider 不支持(stats.thinking_unsupported)。
/// 返回成功响应;headers_ms 已打点。
pub async fn send_stream_with_thinking(
    url: &str,
    bearer: Option<&str>,
    mut body: serde_json::Value,
    thinking_param: Option<thinking::ThinkingParam>,
    provider_id: i64,
    timing: &Timing,
    stats: &mut StreamStats,
) -> Result<reqwest::Response> {
    let mut param = thinking_param;
    let apply = |body: &mut serde_json::Value, p: &Option<thinking::ThinkingParam>| {
        if let (Some(obj), Some(p)) = (body.as_object_mut(), p) {
            for (k, v) in p {
                obj.insert(k.clone(), v.clone());
            }
        }
    };
    apply(&mut body, &param);
    // 最多 4 次:原值 → 降级(none→minimal→low)→ 去字段
    for _ in 0..4 {
        let mut req = shared_client()
            .post(url)
            .header(reqwest::header::ACCEPT_ENCODING, "identity")
            .json(&body);
        if let Some(k) = bearer {
            req = req.bearer_auth(k);
        }
        let resp = req.send().await?;
        let status = resp.status();
        if status.is_success() {
            timing.mark(&mut stats.headers_ms);
            return Ok(resp);
        }
        let text = resp.text().await.unwrap_or_default();
        let Some(cur) = param.clone() else {
            return Err(anyhow!("HTTP {status}: {text}"));
        };
        if !thinking::error_mentions(&cur, status.as_u16(), &text) {
            return Err(anyhow!("HTTP {status}: {text}"));
        }
        if let Some(fb) = thinking::fallback(&cur) {
            param = Some(fb);
            apply(&mut body, &param);
            continue;
        }
        if let Some(obj) = body.as_object_mut() {
            for k in cur.keys() {
                obj.remove(k);
            }
        }
        param = None;
        thinking::mark_unsupported(provider_id);
        stats.thinking_unsupported = true;
    }
    Err(anyhow!("请求多次失败(关思考字段兜底已用尽)"))
}

/// 取字节缓冲里完整 UTF-8 前缀,残缺尾序列留存(多字节字符跨 chunk 分裂保护)
pub fn take_complete_utf8(buf: &mut Vec<u8>) -> String {
    let valid = match std::str::from_utf8(buf) {
        Ok(_) => buf.len(),
        Err(e) => e.valid_up_to(),
    };
    let s = String::from_utf8_lossy(&buf[..valid]).into_owned();
    buf.drain(..valid);
    s
}

/// Base URL 归一化:去尾斜杠;已指到 chat/completions 则不重复拼接
/// 翻译 temperature(§2.2.7):默认 0.3;extra.temperature(0–2)可覆盖
pub const DEFAULT_TEMPERATURE: f64 = 0.3;

pub fn temperature_of(extra: &str) -> f64 {
    serde_json::from_str::<serde_json::Value>(extra)
        .ok()
        .and_then(|v| v.get("temperature").and_then(|t| t.as_f64()))
        .filter(|t| t.is_finite())
        .map(|t| t.clamp(0.0, 2.0))
        .unwrap_or(DEFAULT_TEMPERATURE)
}

/// 首字超时并发重发(验收 F11):等这么久仍无任何输出,就并发再发一个同样的请求,谁先出字用谁
pub const HEDGE_AFTER_MS: u64 = 4000;

/// 是否启用并发重发:本地 Ollama 恒关(重发只会加倍本机负载);其余默认开,extra.hedge=false 可关
pub fn hedge_enabled(kind: &str, extra: &str) -> bool {
    if kind == "ollama" {
        return false;
    }
    serde_json::from_str::<serde_json::Value>(extra)
        .ok()
        .and_then(|v| v.get("hedge").and_then(|h| h.as_bool()))
        .unwrap_or(true)
}

/// 组装 messages:system → 历史轮次 → 本次 user
pub fn chat_messages(system: &str, history: &[(String, String)], user: &str) -> serde_json::Value {
    let mut m = vec![serde_json::json!({ "role": "system", "content": system })];
    for (u, a) in history {
        m.push(serde_json::json!({ "role": "user", "content": u }));
        m.push(serde_json::json!({ "role": "assistant", "content": a }));
    }
    m.push(serde_json::json!({ "role": "user", "content": user }));
    serde_json::Value::Array(m)
}

pub fn models_url(base_url: &str) -> String {
    let b = base_url.trim_end_matches('/');
    let b = b.strip_suffix("/chat/completions").unwrap_or(b);
    format!("{b}/models")
}

pub fn chat_url(base_url: &str) -> String {
    let b = base_url.trim_end_matches('/');
    if b.ends_with("/chat/completions") {
        b.to_string()
    } else {
        format!("{b}/chat/completions")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_normalization() {
        assert_eq!(chat_url("https://api.deepseek.com"), "https://api.deepseek.com/chat/completions");
        assert_eq!(chat_url("https://api.deepseek.com/"), "https://api.deepseek.com/chat/completions");
        assert_eq!(
            chat_url("https://api.deepseek.com/v1/chat/completions"),
            "https://api.deepseek.com/v1/chat/completions"
        );
    }

    #[test]
    fn utf8_chunking_handles_split_char() {
        let mut buf = vec![0xe4, 0xbd]; // "你" 的前两字节
        assert_eq!(take_complete_utf8(&mut buf), "");
        buf.push(0xa0); // 补全第三字节
        assert_eq!(take_complete_utf8(&mut buf), "你");
        assert!(buf.is_empty());
    }

    #[test]
    fn chat_messages_keep_history_order() {
        let h = vec![("u1".to_string(), "a1".to_string()), ("u2".to_string(), "a2".to_string())];
        let m = chat_messages("sys", &h, "u3");
        let roles: Vec<&str> = m.as_array().unwrap().iter().map(|x| x["role"].as_str().unwrap()).collect();
        assert_eq!(roles, vec!["system", "user", "assistant", "user", "assistant", "user"]);
        assert_eq!(m[5]["content"], "u3");
        // 前缀稳定:历史追加一轮后,前面的消息逐字不变 → 服务商前缀缓存可命中
        let m2 = chat_messages("sys", &[h[0].clone()], "u2");
        assert_eq!(m.as_array().unwrap()[0..3], m2.as_array().unwrap()[0..3]);
    }

    #[test]
    fn strip_outer_fence_only_unwraps_whole_markdown_fence() {
        assert_eq!(strip_outer_fence("```markdown\n# Title\n\nBody\n```"), "# Title\n\nBody");
        assert_eq!(strip_outer_fence("```\nplain\n```"), "plain");
        // 真正的代码块(带语言)与内含围栏的文本保持原样
        assert_eq!(strip_outer_fence("```rust\nfn main() {}\n```"), "```rust\nfn main() {}\n```");
        assert_eq!(strip_outer_fence("Intro\n```\ncode\n```"), "Intro\n```\ncode\n```");
        assert_eq!(strip_outer_fence("  hello  "), "hello");
    }

    #[test]
    fn estimate_tokens_mixes_ascii_and_cjk() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("hello world"), 4); // 11 × 0.3 = 3.3 → 4
        assert_eq!(estimate_tokens("翻译"), 2); // 2 × 0.6 = 1.2 → 2
    }

}
