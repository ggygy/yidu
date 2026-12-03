// 微软翻译(Bing 同源):
// - free:Edge 浏览器内置翻译用的匿名接口。GET edge.microsoft.com/translate/auth 换 JWT(约 10 分钟有效,
//   这里缓存 8 分钟),再调 api-edge.cognitive.microsofttranslator.com(Translator v3 协议)。国内直连可用。
// - api:Azure Translator,Ocp-Apim-Subscription-Key(+ 可选 Region)。
// 两种都支持 textType=html(class="notranslate" 不译)与 /dictionary/lookup(带词性的词典释义)。
use super::{check, client, lang_code, MtEngine};
use crate::dict::{DictCard, Sense};
use anyhow::{anyhow, Result};
use async_trait::async_trait;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const FREE_BASE: &str = "https://api-edge.cognitive.microsofttranslator.com";
const API_BASE: &str = "https://api.cognitive.microsofttranslator.com";
const AUTH_URL: &str = "https://edge.microsoft.com/translate/auth";
const TOKEN_TTL: Duration = Duration::from_secs(8 * 60);

pub struct Microsoft {
    base: String,
    key: Option<String>,
    region: String,
    free: bool,
}

/// 授权接口失败后冷却 10 分钟(research/14 实测:部分网络 / UA 下 404),查词链不必每次都白等一个请求
const AUTH_COOLDOWN: Duration = Duration::from_secs(10 * 60);

fn auth_failed_at() -> &'static std::sync::Mutex<Option<Instant>> {
    static F: std::sync::OnceLock<std::sync::Mutex<Option<Instant>>> = std::sync::OnceLock::new();
    F.get_or_init(|| std::sync::Mutex::new(None))
}

fn token_cache() -> &'static Mutex<Option<(String, Instant)>> {
    static C: std::sync::OnceLock<Mutex<Option<(String, Instant)>>> = std::sync::OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

impl Microsoft {
    pub fn new(mode: &str, base_url: &str, key: Option<String>, region: String) -> Self {
        let free = mode != "api";
        let base = if base_url.trim().is_empty() { if free { FREE_BASE } else { API_BASE } } else { base_url.trim() };
        Microsoft { base: base.trim_end_matches('/').to_string(), key, region, free }
    }

    async fn token(&self, refresh: bool) -> Result<String> {
        let mut g = token_cache().lock().await;
        if !refresh {
            if let Some((t, at)) = g.as_ref() {
                if at.elapsed() < TOKEN_TTL {
                    return Ok(t.clone());
                }
            }
        }
        if auth_failed_at().lock().unwrap().is_some_and(|at| at.elapsed() < AUTH_COOLDOWN) {
            return Err(anyhow!("微软免费翻译在当前网络不可用(授权接口拒绝),请稍后再试,或改用 Azure 密钥 / 其他引擎"));
        }
        let fail = |e: anyhow::Error| {
            *auth_failed_at().lock().unwrap() = Some(Instant::now());
            e
        };
        let resp = client().get(AUTH_URL).send().await.map_err(|e| fail(e.into()))?;
        if !resp.status().is_success() {
            return Err(fail(anyhow!(
                "微软免费翻译在当前网络不可用(授权接口 HTTP {}),可改用 Azure 密钥或其他引擎",
                resp.status().as_u16()
            )));
        }
        let t = resp.text().await?.trim().to_string();
        if t.is_empty() || t.contains('<') {
            return Err(fail(anyhow!("微软翻译授权返回异常")));
        }
        *auth_failed_at().lock().unwrap() = None;
        *g = Some((t.clone(), Instant::now()));
        Ok(t)
    }

    /// POST 一个 v3 接口;免费模式 401 时刷新一次令牌重试
    async fn post(&self, path: &str, query: &[(&str, &str)], body: &serde_json::Value) -> Result<serde_json::Value> {
        for attempt in 0..2 {
            let mut req = client().post(format!("{}{path}", self.base)).query(&[("api-version", "3.0")]).query(query).json(body);
            if self.free {
                req = req.bearer_auth(self.token(attempt > 0).await?);
            } else {
                req = req.header("Ocp-Apim-Subscription-Key", self.key.as_deref().unwrap_or_default());
                if !self.region.is_empty() {
                    req = req.header("Ocp-Apim-Subscription-Region", &self.region);
                }
            }
            let resp = req.send().await?;
            if self.free && attempt == 0 && resp.status() == reqwest::StatusCode::UNAUTHORIZED {
                continue;
            }
            return Ok(check(resp, "微软翻译").await?.json().await?);
        }
        Err(anyhow!("微软翻译授权失败"))
    }
}

pub fn parse_translate(v: &serde_json::Value) -> Result<Vec<String>> {
    v.as_array()
        .ok_or_else(|| anyhow!("微软翻译返回格式异常"))?
        .iter()
        .map(|item| {
            item.pointer("/translations/0/text")
                .and_then(|t| t.as_str())
                .map(String::from)
                .ok_or_else(|| anyhow!("微软翻译缺少译文"))
        })
        .collect()
}

fn pos_short(tag: &str) -> &'static str {
    match tag {
        "NOUN" => "n",
        "VERB" | "MODAL" => "v",
        "ADJ" => "adj",
        "ADV" => "adv",
        "PREP" => "prep",
        "CONJ" => "conj",
        "PRON" => "pron",
        "DET" => "det",
        "NUM" => "num",
        _ => "",
    }
}

/// /dictionary/lookup → 按词性归并的义项(每个词性最多 6 个译法)
pub fn parse_dictionary(v: &serde_json::Value) -> Vec<Sense> {
    let mut senses: Vec<Sense> = Vec::new();
    let Some(list) = v.pointer("/0/translations").and_then(|t| t.as_array()) else { return senses };
    for t in list {
        let target = t.get("displayTarget").and_then(|x| x.as_str()).unwrap_or("").trim();
        if target.is_empty() {
            continue;
        }
        let pos = pos_short(t.get("posTag").and_then(|x| x.as_str()).unwrap_or(""));
        match senses.iter_mut().find(|s| s.pos == pos) {
            Some(s) => {
                if s.gloss.split('；').count() < 6 && !s.gloss.split('；').any(|g| g == target) {
                    s.gloss.push('；');
                    s.gloss.push_str(target);
                }
            }
            None => senses.push(Sense { pos: pos.to_string(), gloss: target.to_string() }),
        }
    }
    senses
}

#[async_trait]
impl MtEngine for Microsoft {
    fn html(&self) -> bool {
        true
    }
    fn limits(&self) -> (usize, usize) {
        (100, 9000) // 官方上限 1000 项 / 5 万字符;免费接口保守些
    }
    async fn translate(&self, texts: &[String], from: Option<&str>, to: &str) -> Result<Vec<String>> {
        let to = lang_code("microsoft", to, true)?;
        let from = from.map(|f| lang_code("microsoft", f, false)).transpose()?;
        let mut q: Vec<(&str, &str)> = vec![("to", to.as_str()), ("textType", "html")];
        if let Some(f) = from.as_deref() {
            q.push(("from", f));
        }
        let body = serde_json::Value::Array(texts.iter().map(|t| serde_json::json!({ "Text": t })).collect());
        let out = parse_translate(&self.post("/translate", &q, &body).await?)?;
        if out.len() != texts.len() {
            return Err(anyhow!("微软翻译返回条数不符"));
        }
        Ok(out)
    }
    async fn lookup_word(&self, word: &str, to: &str) -> Result<Option<DictCard>> {
        let to_code = lang_code("microsoft", to, true)?;
        let body = serde_json::json!([{ "Text": word }]);
        let mut card = DictCard::default();
        if let Ok(v) = self.post("/dictionary/lookup", &[("from", "en"), ("to", to_code.as_str())], &body).await {
            card.senses = parse_dictionary(&v);
        }
        if card.senses.is_empty() {
            let out = self.translate(&[word.to_string()], Some("en"), to).await?;
            let t = out.into_iter().next().unwrap_or_default();
            if t.trim().is_empty() || t.trim().eq_ignore_ascii_case(word) {
                return Ok(None);
            }
            card.mt = t.trim().to_string();
        }
        Ok(Some(card))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_translate_and_dictionary() {
        let v = serde_json::json!([{ "translations": [{ "text": "你好", "to": "zh-Hans" }] }, { "translations": [{ "text": "世界" }] }]);
        assert_eq!(parse_translate(&v).unwrap(), vec!["你好", "世界"]);
        let d = serde_json::json!([{ "normalizedSource": "run", "translations": [
            { "displayTarget": "运行", "posTag": "VERB" },
            { "displayTarget": "跑", "posTag": "VERB" },
            { "displayTarget": "运行", "posTag": "VERB" },
            { "displayTarget": "奔跑", "posTag": "NOUN" }
        ]}]);
        let s = parse_dictionary(&d);
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].pos.as_str(), s[0].gloss.as_str()), ("v", "运行；跑"));
        assert_eq!((s[1].pos.as_str(), s[1].gloss.as_str()), ("n", "奔跑"));
    }
}
