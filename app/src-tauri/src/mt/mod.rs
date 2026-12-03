// 机器翻译引擎(v0.7):微软(Bing)/ Google / DeepL,与大模型 Provider 并列存在 providers 表里。
// kind = microsoft | google | deepl;model 字段存接入方式:
//   free   免密钥(微软 Edge 翻译接口 / Google gtx;可达性看网络,见 research/14-mt-engines.md)
//   api    官方 API + 用户自己的密钥(Azure Translator / Google Cloud v2 / DeepL API)
//   deeplx 自建 DeepLX 兼容地址(base_url;密钥可选,作 Bearer token)
// extra.region:Azure 资源区域(api 模式可选)。
// 整篇翻译走 translate.rs 的 run_mt(segment.rs 做 Markdown 进出);查词走 lookup_word。
pub mod deepl;
pub mod google;
pub mod microsoft;
pub mod segment;

use crate::db::ProviderRow;
use crate::dict::DictCard;
use anyhow::{anyhow, Result};
use async_trait::async_trait;
use std::time::Duration;

pub const KINDS: &[&str] = &["microsoft", "google", "deepl"];

pub fn is_mt(kind: &str) -> bool {
    KINDS.contains(&kind)
}

/// 该配置是否必须有密钥才能用
pub fn needs_key(kind: &str, mode: &str) -> bool {
    is_mt(kind) && mode == "api"
}

#[async_trait]
pub trait MtEngine: Send + Sync {
    /// 引擎是否理解 HTML(决定 segment 走 HTML 还是 token 模式)
    fn html(&self) -> bool;
    /// 单请求上限:(片段数, 字符数)
    fn limits(&self) -> (usize, usize);
    /// 批量翻译;from = None 为自动识别源语言;from / to 为应用语言代码(zh/en/…)
    async fn translate(&self, texts: &[String], from: Option<&str>, to: &str) -> Result<Vec<String>>;
    /// 单词查询:默认就是翻译一下,放在卡片的「译」行
    async fn lookup_word(&self, word: &str, to: &str) -> Result<Option<DictCard>> {
        let out = self.translate(&[word.to_string()], Some("en"), to).await?;
        let t = out.into_iter().next().unwrap_or_default();
        let t = t.trim();
        if t.is_empty() || t.eq_ignore_ascii_case(word) {
            return Ok(None);
        }
        Ok(Some(DictCard { mt: t.to_string(), ..Default::default() }))
    }
}

/// 各引擎的语言代码(应用只内置 8 语;自定义语言机翻引擎不支持)
pub fn lang_code(engine: &str, code: &str, target: bool) -> Result<String> {
    let c = match (engine, code) {
        ("deepl", "zh") => if target { "ZH-HANS" } else { "ZH" },
        ("deepl", "en") => if target { "EN-US" } else { "EN" },
        ("deepl", c) if ["ja", "ko", "fr", "de", "es", "ru"].contains(&c) => return Ok(c.to_uppercase()),
        ("microsoft", "zh") => "zh-Hans",
        ("google", "zh") => "zh-CN",
        (_, c) if ["en", "ja", "ko", "fr", "de", "es", "ru"].contains(&c) => c,
        (_, c) if c.starts_with('~') => return Err(anyhow!("翻译引擎不支持自定义语言「{}」,请改用大模型翻译", &c[1..])),
        (_, c) => return Err(anyhow!("翻译引擎不支持语言 {c}")),
    };
    Ok(c.to_string())
}

/// 方向编码 "en2zh" / "?2zh" → (Some("en") | None, "zh")
pub fn split_direction(direction: &str) -> (Option<String>, String) {
    let (a, b) = direction.split_once('2').unwrap_or(("en", "zh"));
    ((a != "?" && !a.is_empty()).then(|| a.to_string()), b.to_string())
}

pub fn client() -> &'static reqwest::Client {
    static C: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5)) // 国内直连 Google 是黑洞路由:5s 内报错,不挂满内核超时
            .timeout(Duration::from_secs(60))
            .gzip(true)
            .user_agent("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130 Safari/537.36")
            .build()
            .expect("mt client")
    })
}

/// 非 2xx → 带状态码与正文摘要的错误(设置页按状态码分类提示)
pub async fn check(resp: reqwest::Response, who: &str) -> Result<reqwest::Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let body: String = resp.text().await.unwrap_or_default().chars().take(300).collect();
    Err(anyhow!("HTTP {status}: {who} {body}"))
}

pub fn build(row: &ProviderRow) -> Result<Box<dyn MtEngine>> {
    build_with_key(row, crate::keychain::effective_key(row.id))
}

pub fn build_with_key(row: &ProviderRow, key: Option<String>) -> Result<Box<dyn MtEngine>> {
    let key = key.filter(|k| !k.trim().is_empty()).map(|k| k.trim().to_string());
    let mode = row.model.as_str();
    if needs_key(&row.kind, mode) && key.is_none() {
        return Err(anyhow!("「{}」使用官方 API,需要先填写密钥", row.name));
    }
    let region = serde_json::from_str::<serde_json::Value>(&row.extra)
        .ok()
        .and_then(|v| v.get("region").and_then(|r| r.as_str()).map(String::from))
        .unwrap_or_default();
    Ok(match row.kind.as_str() {
        "microsoft" => Box::new(microsoft::Microsoft::new(mode, &row.base_url, key, region)),
        "google" => Box::new(google::Google::new(mode, &row.base_url, key)),
        "deepl" => Box::new(deepl::Deepl::new(mode, &row.base_url, key)?),
        k => return Err(anyhow!("未知翻译引擎:{k}")),
    })
}

/// 把机翻引擎包成 Provider:设置页「测试」、Provider 列表沿用同一套命令
pub struct MtProvider(pub Box<dyn MtEngine>);

#[async_trait]
impl crate::providers::Provider for MtProvider {
    async fn stream_chat(
        &self,
        _system: &str,
        _history: &[(String, String)],
        _user: &str,
        _tx: tokio::sync::mpsc::UnboundedSender<crate::sse::SsePayload>,
        _cancel: crate::providers::CancelCheck,
    ) -> Result<crate::providers::StreamStats> {
        Err(anyhow!("翻译引擎不支持对话,请改用大模型"))
    }
    async fn test_conn(&self) -> Result<u64> {
        let t = std::time::Instant::now();
        let out = self.0.translate(&["Hello, world".to_string()], Some("en"), "zh").await?;
        if out.first().is_none_or(|s| s.trim().is_empty()) {
            return Err(anyhow!("引擎返回了空译文"));
        }
        Ok(t.elapsed().as_millis() as u64)
    }
    async fn list_models(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
    async fn transcribe_image(&self, _image_b64: &str, _mime: &str) -> Result<String> {
        Err(anyhow!("翻译引擎不支持识图,请在「截图识别」里选择大模型"))
    }
}

/// 按引擎上限把片段装成多个请求(下标分组)
pub fn pack(texts: &[String], max_n: usize, max_chars: usize) -> Vec<Vec<usize>> {
    let mut out: Vec<Vec<usize>> = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    let mut chars = 0;
    for (i, t) in texts.iter().enumerate() {
        let n = t.chars().count();
        if !cur.is_empty() && (cur.len() >= max_n || chars + n > max_chars) {
            out.push(std::mem::take(&mut cur));
            chars = 0;
        }
        cur.push(i);
        chars += n;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_codes() {
        assert_eq!(lang_code("deepl", "zh", true).unwrap(), "ZH-HANS");
        assert_eq!(lang_code("deepl", "zh", false).unwrap(), "ZH");
        assert_eq!(lang_code("deepl", "en", true).unwrap(), "EN-US");
        assert_eq!(lang_code("deepl", "ja", true).unwrap(), "JA");
        assert_eq!(lang_code("microsoft", "zh", true).unwrap(), "zh-Hans");
        assert_eq!(lang_code("google", "zh", true).unwrap(), "zh-CN");
        assert_eq!(lang_code("google", "fr", true).unwrap(), "fr");
        assert!(lang_code("google", "~泰语", true).unwrap_err().to_string().contains("泰语"));
        assert_eq!(split_direction("?2zh"), (None, "zh".to_string()));
        assert_eq!(split_direction("en2ja"), (Some("en".to_string()), "ja".to_string()));
    }

    #[test]
    fn packing_respects_limits() {
        let t: Vec<String> = ["aaaa", "bb", "cccccc", "d"].iter().map(|s| s.to_string()).collect();
        assert_eq!(pack(&t, 2, 100), vec![vec![0, 1], vec![2, 3]]);
        assert_eq!(pack(&t, 10, 7), vec![vec![0, 1], vec![2, 3]]);
        assert_eq!(pack(&t, 10, 3), vec![vec![0], vec![1], vec![2], vec![3]]); // 单个超长也自成一组
    }

    #[test]
    fn api_mode_requires_key() {
        let row = ProviderRow {
            id: -1, name: "DeepL".into(), kind: "deepl".into(), base_url: String::new(), model: "api".into(),
            extra: "{}".into(), is_active: false, has_key: false,
        };
        assert!(build_with_key(&row, None).is_err());
        assert!(build_with_key(&row, Some("abc:fx".into())).is_ok());
    }
}
