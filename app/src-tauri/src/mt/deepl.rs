// DeepL:
// - api:官方 API(DeepL-Auth-Key)。密钥以 ":fx" 结尾是免费版 → api-free.deepl.com,否则 api.deepl.com。
//   tag_handling=html(translate="no" 不译),一次最多 50 段。
// - deeplx:自建 DeepLX 兼容地址(base_url 为完整的 …/translate),一次一段,可选 Bearer token。
// DeepL 没有免密钥的官方接口:model=free 视同 deeplx(必须填地址)。
use super::{check, client, lang_code, MtEngine};
use anyhow::{anyhow, Result};
use async_trait::async_trait;

pub struct Deepl {
    url: String,
    key: Option<String>,
    deeplx: bool,
}

impl Deepl {
    pub fn new(mode: &str, base_url: &str, key: Option<String>) -> Result<Self> {
        let deeplx = mode != "api";
        let base = base_url.trim().trim_end_matches('/');
        if deeplx {
            if base.is_empty() {
                return Err(anyhow!("DeepLX 需要填写服务地址(如 http://localhost:1188/translate)"));
            }
            return Ok(Deepl { url: base.to_string(), key, deeplx });
        }
        let host = if !base.is_empty() {
            base.to_string()
        } else if key.as_deref().is_some_and(|k| k.ends_with(":fx")) {
            "https://api-free.deepl.com".into()
        } else {
            "https://api.deepl.com".into()
        };
        let url = if host.ends_with("/v2/translate") { host } else { format!("{host}/v2/translate") };
        Ok(Deepl { url, key, deeplx })
    }
}

pub fn parse_api(v: &serde_json::Value) -> Result<Vec<String>> {
    v.get("translations")
        .and_then(|t| t.as_array())
        .ok_or_else(|| anyhow!("DeepL 返回格式异常"))?
        .iter()
        .map(|t| t.get("text").and_then(|x| x.as_str()).map(String::from).ok_or_else(|| anyhow!("DeepL 缺少译文")))
        .collect()
}

/// DeepLX:{"code":200,"data":"译文"};批量时 data 是数组(取第一条,本实现一次只发一段)
pub fn parse_deeplx(v: &serde_json::Value) -> Result<String> {
    if let Some(code) = v.get("code").and_then(|c| c.as_i64()) {
        if code != 200 {
            return Err(anyhow!("DeepLX 返回错误 {code}: {}", v.get("message").and_then(|m| m.as_str()).unwrap_or("")));
        }
    }
    let d = v.get("data");
    d.and_then(|d| d.as_str().or_else(|| d.get(0).and_then(|x| x.as_str())))
        .map(String::from)
        .ok_or_else(|| anyhow!("DeepLX 缺少译文"))
}

#[async_trait]
impl MtEngine for Deepl {
    fn html(&self) -> bool {
        !self.deeplx // DeepLX 多数实现不透传 tag_handling,走 token 模式更稳
    }
    fn limits(&self) -> (usize, usize) {
        // DeepLX 匿名上限是整次请求 1500 字符(超出 413);官方 API 按 50 条 + 128KiB 请求体
        if self.deeplx { (1, 1400) } else { (50, 30000) }
    }
    async fn translate(&self, texts: &[String], from: Option<&str>, to: &str) -> Result<Vec<String>> {
        let target = lang_code("deepl", to, true)?;
        let source = from.map(|f| lang_code("deepl", f, false)).transpose()?;
        if self.deeplx {
            let mut out = Vec::with_capacity(texts.len());
            for t in texts {
                let mut body = serde_json::json!({ "text": t, "target_lang": target.split('-').next().unwrap_or("ZH") });
                body["source_lang"] = source.clone().unwrap_or_else(|| "auto".into()).into();
                let mut req = client().post(&self.url).json(&body);
                if let Some(k) = &self.key {
                    req = req.bearer_auth(k);
                }
                out.push(parse_deeplx(&check(req.send().await?, "DeepLX").await?.json().await?)?);
            }
            return Ok(out);
        }
        // segment 的不译占位都是 <span translate="no">;DeepL 文档没写 translate="no",用 ignore_tags 兜住
        let mut body = serde_json::json!({ "text": texts, "target_lang": target, "tag_handling": "html", "ignore_tags": ["span"] });
        if let Some(s) = source {
            body["source_lang"] = s.into();
        }
        let resp = client()
            .post(&self.url)
            .header("Authorization", format!("DeepL-Auth-Key {}", self.key.as_deref().unwrap_or_default()))
            .json(&body)
            .send()
            .await?;
        let out = parse_api(&check(resp, "DeepL").await?.json().await?)?;
        if out.len() != texts.len() {
            return Err(anyhow!("DeepL 返回条数不符"));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_and_parsing() {
        assert_eq!(Deepl::new("api", "", Some("k:fx".into())).unwrap().url, "https://api-free.deepl.com/v2/translate");
        assert_eq!(Deepl::new("api", "", Some("k".into())).unwrap().url, "https://api.deepl.com/v2/translate");
        assert!(Deepl::new("deeplx", "", None).is_err());
        let v = serde_json::json!({ "translations": [{ "detected_source_language": "EN", "text": "你好" }] });
        assert_eq!(parse_api(&v).unwrap(), vec!["你好"]);
        assert_eq!(parse_deeplx(&serde_json::json!({ "code": 200, "data": "你好" })).unwrap(), "你好");
        assert!(parse_deeplx(&serde_json::json!({ "code": 429, "message": "too many" })).is_err());
        let one: serde_json::Value = serde_json::from_str(include_str!("../fixtures/deeplx/deeplx_translate_single_200.json")).unwrap();
        assert!(!parse_deeplx(&one).unwrap().is_empty());
        let many: serde_json::Value = serde_json::from_str(include_str!("../fixtures/deeplx/deeplx_translate_batch_200.json")).unwrap();
        assert_eq!(parse_deeplx(&many).unwrap(), "你好，世界！");
    }
}
