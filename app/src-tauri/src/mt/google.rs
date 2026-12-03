// Google 翻译:
// - free:translate.googleapis.com 的 gtx 客户端接口(免密钥;可达性看网络,家用直连常不通,需系统代理 —— reqwest 读系统代理)。
//   整段翻译走 translate_a/t?format=html:多个 q 一次批量、返回同序数组,标签与 translate="no" 原样保留(research/14 §2.4 实测);
//   GET 有 URL 长度上限,按字符数保守切批。查词走 translate_a/single 的 dt=bd(词性 + 译法 + base_form 原形)。
// - api:Google Cloud Translation v2(?key=),format=html,一次最多 128 段。
use super::{check, client, lang_code, MtEngine};
use crate::dict::{DictCard, Sense};
use anyhow::{anyhow, Result};
use async_trait::async_trait;

const FREE_URL: &str = "https://translate.googleapis.com/translate_a/single";
const FREE_BATCH_URL: &str = "https://translate.googleapis.com/translate_a/t";
const API_URL: &str = "https://translation.googleapis.com/language/translate/v2";

pub struct Google {
    url: String,
    key: Option<String>,
    free: bool,
}

impl Google {
    pub fn new(mode: &str, base_url: &str, key: Option<String>) -> Self {
        let free = mode != "api";
        let url = if base_url.trim().is_empty() { if free { FREE_URL } else { API_URL } } else { base_url.trim() };
        Google { url: url.to_string(), key, free }
    }

    async fn gtx(&self, text: &str, from: Option<&str>, to: &str, dict: bool) -> Result<serde_json::Value> {
        let sl = from.map(|f| lang_code("google", f, false)).transpose()?.unwrap_or_else(|| "auto".into());
        let tl = lang_code("google", to, true)?;
        let mut q: Vec<(&str, &str)> = vec![("client", "gtx"), ("sl", &sl), ("tl", &tl), ("hl", "en"), ("dj", "1"), ("dt", "t"), ("q", text)];
        if dict {
            q.push(("dt", "bd"));
        }
        let resp = client().get(&self.url).query(&q).send().await.map_err(|e| {
            if e.is_connect() || e.is_timeout() {
                anyhow!("连不上 Google 翻译(国内网络需要系统代理):{e}")
            } else {
                e.into()
            }
        })?;
        Ok(check(resp, "Google 翻译").await?.json().await?)
    }

    /// translate_a/t?format=html:多 q 批量
    async fn gtx_batch(&self, texts: &[String], from: Option<&str>, to: &str) -> Result<Vec<String>> {
        let sl = from.map(|f| lang_code("google", f, false)).transpose()?.unwrap_or_else(|| "auto".into());
        let tl = lang_code("google", to, true)?;
        let mut q: Vec<(&str, &str)> = vec![("client", "gtx"), ("format", "html"), ("sl", &sl), ("tl", &tl)];
        q.extend(texts.iter().map(|t| ("q", t.as_str())));
        let url = if self.url == FREE_URL { FREE_BATCH_URL } else { self.url.as_str() };
        let resp = client().get(url).query(&q).send().await.map_err(|e| {
            if e.is_connect() || e.is_timeout() {
                anyhow!("连不上 Google 翻译(国内网络需要系统代理):{e}")
            } else {
                e.into()
            }
        })?;
        let out = parse_gtx_batch(&check(resp, "Google 翻译").await?.json().await?)?;
        if out.len() != texts.len() {
            return Err(anyhow!("Google 翻译返回条数不符"));
        }
        Ok(out.iter().map(|t| tidy_cjk(t)).collect())
    }
}

/// translate_a/t:["译文", …];sl=auto 时可能是 [["译文","en"], …];单条时可能直接是字符串
pub fn parse_gtx_batch(v: &serde_json::Value) -> Result<Vec<String>> {
    let one = |x: &serde_json::Value| x.as_str().or_else(|| x.get(0).and_then(|y| y.as_str())).map(String::from);
    if let Some(s) = v.as_str() {
        return Ok(vec![s.to_string()]);
    }
    v.as_array()
        .ok_or_else(|| anyhow!("Google 翻译返回格式异常"))?
        .iter()
        .map(|x| one(x).ok_or_else(|| anyhow!("Google 翻译缺少译文")))
        .collect()
}

/// gtx 会在中文全角标点前多留一个空格(「yidu</span> 。」)
pub fn tidy_cjk(s: &str) -> String {
    static R: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| regex::Regex::new(r"[ \t]+([，。！？；：、）」』”])").expect("内置正则")).replace_all(s, "$1").into_owned()
}

/// gtx dj=1:sentences[].trans 拼接
pub fn parse_gtx(v: &serde_json::Value) -> String {
    v.get("sentences")
        .and_then(|s| s.as_array())
        .map(|a| a.iter().filter_map(|s| s.get("trans").and_then(|t| t.as_str())).collect::<String>())
        .unwrap_or_default()
}

fn pos_short(p: &str) -> String {
    match p {
        "noun" => "n",
        "verb" => "v",
        "adjective" => "adj",
        "adverb" => "adv",
        "preposition" => "prep",
        "conjunction" => "conj",
        "pronoun" => "pron",
        "interjection" => "int",
        "article" => "art",
        "abbreviation" => "abbr",
        other => other,
    }
    .to_string()
}

/// gtx dt=bd:dict[].{pos, terms[]} → 义项;base_form 是词头(running → run)
pub fn parse_gtx_dict(v: &serde_json::Value) -> (Vec<Sense>, Option<String>) {
    let mut senses = Vec::new();
    let mut base = None;
    for d in v.get("dict").and_then(|d| d.as_array()).into_iter().flatten() {
        let terms: Vec<&str> = d.get("terms").and_then(|t| t.as_array()).into_iter().flatten().filter_map(|t| t.as_str()).take(6).collect();
        if terms.is_empty() {
            continue;
        }
        if base.is_none() {
            base = d.get("base_form").and_then(|b| b.as_str()).map(String::from);
        }
        senses.push(Sense { pos: pos_short(d.get("pos").and_then(|p| p.as_str()).unwrap_or("")), gloss: terms.join("；") });
    }
    (senses, base)
}

pub fn parse_v2(v: &serde_json::Value) -> Result<Vec<String>> {
    v.pointer("/data/translations")
        .and_then(|t| t.as_array())
        .ok_or_else(|| anyhow!("Google 翻译返回格式异常"))?
        .iter()
        .map(|t| t.get("translatedText").and_then(|x| x.as_str()).map(String::from).ok_or_else(|| anyhow!("Google 翻译缺少译文")))
        .collect()
}

#[async_trait]
impl MtEngine for Google {
    fn html(&self) -> bool {
        true
    }
    fn limits(&self) -> (usize, usize) {
        // free:GET 的 URL 长度有限(HTML 标签编码后膨胀),保守取 2500 字符;v2:官方 128 条 / 100KB
        if self.free { (40, 2500) } else { (100, 25000) }
    }
    async fn translate(&self, texts: &[String], from: Option<&str>, to: &str) -> Result<Vec<String>> {
        if self.free {
            return self.gtx_batch(texts, from, to).await;
        }
        let mut body = serde_json::json!({ "q": texts, "target": lang_code("google", to, true)?, "format": "html" });
        if let Some(f) = from {
            body["source"] = lang_code("google", f, false)?.into();
        }
        let resp = client().post(&self.url).query(&[("key", self.key.as_deref().unwrap_or_default())]).json(&body).send().await?;
        let out = parse_v2(&check(resp, "Google 翻译").await?.json().await?)?;
        if out.len() != texts.len() {
            return Err(anyhow!("Google 翻译返回条数不符"));
        }
        Ok(out)
    }
    async fn lookup_word(&self, word: &str, to: &str) -> Result<Option<DictCard>> {
        if !self.free {
            let t = self.translate(&[word.to_string()], Some("en"), to).await?.into_iter().next().unwrap_or_default();
            return Ok((!t.trim().is_empty() && !t.trim().eq_ignore_ascii_case(word)).then(|| DictCard { mt: t.trim().to_string(), ..Default::default() }));
        }
        let v = self.gtx(word, Some("en"), to, true).await?;
        let (senses, base) = parse_gtx_dict(&v);
        let mt = parse_gtx(&v);
        if senses.is_empty() && (mt.trim().is_empty() || mt.trim().eq_ignore_ascii_case(word)) {
            return Ok(None);
        }
        Ok(Some(DictCard {
            senses,
            mt: mt.trim().to_string(),
            lemma_hint: base.filter(|b| !b.eq_ignore_ascii_case(word)).unwrap_or_default(),
            ..Default::default()
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gtx_and_v2() {
        let v = serde_json::json!({
            "sentences": [{ "trans": "你好,", "orig": "Hello," }, { "trans": "世界", "orig": "world" }],
            "dict": [{ "pos": "verb", "terms": ["跑", "运行"], "base_form": "run" }, { "pos": "noun", "terms": [] }]
        });
        assert_eq!(parse_gtx(&v), "你好,世界");
        let (s, base) = parse_gtx_dict(&v);
        assert_eq!(s.len(), 1);
        assert_eq!((s[0].pos.as_str(), s[0].gloss.as_str()), ("v", "跑；运行"));
        assert_eq!(base.as_deref(), Some("run"));
        let batch: serde_json::Value = serde_json::from_str(include_str!("../fixtures/gtx/t_html_multi_q.json")).unwrap();
        let out: Vec<String> = parse_gtx_batch(&batch).unwrap().iter().map(|t| tidy_cjk(t)).collect();
        assert_eq!(out.len(), 2);
        assert!(out[0].ends_with(r#"<span class="notranslate">yidu</span>。"#), "{}", out[0]);
        assert_eq!(parse_gtx_batch(&serde_json::json!([["你好", "en"]])).unwrap(), vec!["你好"]);
        // 实测:went 的 base_form = go;生僻词 / 不存在的词没有 dict
        let went: serde_json::Value = serde_json::from_str(include_str!("../fixtures/gtx/bd_went.json")).unwrap();
        assert_eq!(parse_gtx_dict(&went).1.as_deref(), Some("go"));
        let miss: serde_json::Value = serde_json::from_str(include_str!("../fixtures/gtx/bd_miss_zzxqvbn.json")).unwrap();
        assert!(parse_gtx_dict(&miss).0.is_empty());
        let v2 = serde_json::json!({ "data": { "translations": [{ "translatedText": "<b>你好</b>" }] } });
        assert_eq!(parse_v2(&v2).unwrap(), vec!["<b>你好</b>"]);
    }
}
