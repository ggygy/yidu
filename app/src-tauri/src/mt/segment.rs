// 机翻引擎的 Markdown 进出转换:引擎只懂纯文本 / HTML,不懂 Markdown。
// 块 → 逻辑行(结构前缀 + 正文);正文的行内 Markdown → 受控 HTML(<b>/<i>/<s>/<a>/不译 span),
// 引擎译完再按我们自己发出的那几种标签逆转回 Markdown。代码、URL、图片、行内 HTML、术语译法
// 一律做成「不译」占位,原文由本地表还原,引擎碰不到。
// 不支持 HTML 的引擎(Google 免费接口)走 token 模式:占位写成 [[N]],Markdown 记号原样送出。
use pulldown_cmark::{Event, LinkType, Options, Parser, Tag, TagEnd};
use regex::Regex;
use std::sync::OnceLock;

/// 一块拆出的结构:行骨架 + 待译片段
#[derive(Debug, Clone)]
pub struct Prepared {
    lines: Vec<Line>,
    /// 送引擎的片段(HTML 或 token 文本)
    pub segments: Vec<String>,
    slots: Vec<Vec<String>>,
    /// 本块命中的术语 (原文, 译法)
    pub hits: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
enum Line {
    /// 原样保留
    Keep(String),
    /// 前缀 + 第 seg 个片段的译文 + 后缀
    Seg { prefix: String, seg: usize, suffix: String },
    /// 表格行:各单元格
    Row { lead: String, cells: Vec<Cell>, trail: String },
}

#[derive(Debug, Clone)]
enum Cell {
    Keep(String),
    Seg { pad_l: String, seg: usize, pad_r: String },
}

fn re(cell: &'static OnceLock<Regex>, p: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(p).expect("内置正则"))
}

/// 行首结构前缀:缩进、引用 >、列表记号(含任务框)、标题 #
fn prefix_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^(\s*(?:>\s?)*\s*(?:(?:[-*+]|\d{1,9}[.)])\s+(?:\[[ xX]\]\s+)?)?(?:#{1,6}\s+)?)")
}

fn is_fence(line: &str) -> bool {
    let t = line.trim_start().trim_start_matches(|c: char| c == '>' || c.is_whitespace());
    t.starts_with("```") || t.starts_with("~~~")
}

/// 表格行:块里有表格分隔行(|---|)时,含 | 的行都是表格行(GFM 允许省略首尾竖线)
fn is_table_row(line: &str, table_mode: bool) -> bool {
    table_mode && line.contains('|') && !is_table_rule(line)
}

/// 单元格译文里未转义的 | 补转义(已有的 \| 不动)
fn escape_pipes(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut prev = '\0';
    for c in s.chars() {
        if c == '|' && prev != '\\' {
            o.push('\\');
        }
        o.push(c);
        prev = c;
    }
    o
}

fn is_table_rule(line: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^\s*\|?\s*:?-{1,}:?\s*(\|\s*:?-{1,}:?\s*)*\|?\s*$").is_match(line)
}

fn is_passthrough(line: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    // 空行 / 分隔线 / setext 下划线 / 链接定义 / 整行 HTML
    re(&R, r"^\s*$|^\s*(?:[-*_]\s*){3,}$|^\s*=+\s*$|^\s*\[[^\]]+\]:\s|^\s*<[^>]+>\s*$").is_match(line)
}

/// 硬换行结尾(两个以上空格,或反斜杠)
fn hard_break_suffix(line: &str) -> (&str, &str) {
    if let Some(s) = line.strip_suffix('\\') {
        return (s, "\\");
    }
    let trimmed = line.trim_end_matches(' ');
    if line.len() - trimmed.len() >= 2 {
        return (trimmed, &line[trimmed.len()..]);
    }
    (line.trim_end(), "")
}

fn quote_depth(prefix: &str) -> usize {
    prefix.chars().filter(|c| *c == '>').count()
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF)
}

/// 表格行按未转义、不在行内码里的 | 切单元格
fn split_cells(row: &str) -> Vec<String> {
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut in_code = false;
    let mut prev = '\0';
    for c in row.chars() {
        if c == '`' {
            in_code = !in_code;
        }
        if c == '|' && !in_code && prev != '\\' {
            cells.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
        prev = c;
    }
    cells.push(cur);
    cells
}

/// 把块拆成待译片段。html=true 产出受控 HTML;否则 token 文本
pub fn prepare(src: &str, html: bool, terms: &[(Regex, String, String)]) -> Prepared {
    let mut p = Prepared { lines: Vec::new(), segments: Vec::new(), slots: Vec::new(), hits: Vec::new() };
    let mut in_fence = false;
    let table_mode = src.lines().any(|l| l.contains('|') && is_table_rule(l));
    // 逻辑行累积(软换行续行拼成一行送译,保住句子上下文)
    let mut pending: Option<(String, String, String)> = None; // prefix, content, suffix
    let flush = |p: &mut Prepared, pending: &mut Option<(String, String, String)>| {
        if let Some((prefix, content, suffix)) = pending.take() {
            if content.trim().is_empty() {
                p.lines.push(Line::Keep(format!("{prefix}{content}{suffix}")));
            } else {
                let seg = p.add_segment(&content, html, terms);
                p.lines.push(Line::Seg { prefix, seg, suffix });
            }
        }
    };
    for line in src.split('\n') {
        if in_fence || is_fence(line) {
            flush(&mut p, &mut pending);
            if is_fence(line) {
                in_fence = !in_fence;
            }
            p.lines.push(Line::Keep(line.to_string()));
            continue;
        }
        if is_passthrough(line) || is_table_rule(line) {
            flush(&mut p, &mut pending);
            p.lines.push(Line::Keep(line.to_string()));
            continue;
        }
        if is_table_row(line, table_mode) {
            flush(&mut p, &mut pending);
            let lead_len = line.len() - line.trim_start().len();
            let body = line.trim();
            let lead_pipe = body.starts_with('|');
            let inner = body.strip_prefix('|').unwrap_or(body);
            let (inner, closed) = match inner.strip_suffix('|') {
                Some(i) if !i.ends_with('\\') => (i, true),
                _ => (inner, false),
            };
            let cells = split_cells(inner)
                .into_iter()
                .map(|c| {
                    let t = c.trim();
                    if t.is_empty() {
                        return Cell::Keep(c);
                    }
                    let pad_l = c[..c.len() - c.trim_start().len()].to_string();
                    let pad_r = c[c.trim_end().len()..].to_string();
                    let seg = p.add_segment(t, html, terms);
                    Cell::Seg { pad_l, seg, pad_r }
                })
                .collect();
            let trail = format!("{}{}", if closed { "|" } else { "" }, &line[line.trim_end().len()..]);
            p.lines.push(Line::Row { lead: format!("{}{}", &line[..lead_len], if lead_pipe { "|" } else { "" }), cells, trail });
            continue;
        }
        let prefix = prefix_re().find(line).map(|m| m.as_str()).unwrap_or("");
        let rest = &line[prefix.len()..];
        let (content, suffix) = hard_break_suffix(rest);
        let structural = prefix.contains(|c: char| c == '#' || c == '-' || c == '*' || c == '+' || c.is_ascii_digit());
        // 续行:没有列表 / 标题记号,且与上一逻辑行同一引用层级
        let cont = !structural
            && matches!(&pending, Some((pp, _, ps)) if ps.is_empty() && quote_depth(pp) == quote_depth(prefix));
        if cont {
            if let Some((_, c, s)) = pending.as_mut() {
                let joiner = match (c.chars().last(), content.chars().next()) {
                    (Some(a), Some(b)) if is_cjk(a) && is_cjk(b) => "",
                    _ => " ",
                };
                c.push_str(joiner);
                c.push_str(content.trim_start());
                *s = suffix.to_string();
            }
            if !suffix.is_empty() {
                flush(&mut p, &mut pending);
            }
            continue;
        }
        flush(&mut p, &mut pending);
        pending = Some((prefix.to_string(), content.to_string(), suffix.to_string()));
        if !suffix.is_empty() || prefix.contains('#') {
            // 硬换行 / ATX 标题:单行成段,下一行不能并进来
            flush(&mut p, &mut pending);
        }
    }
    flush(&mut p, &mut pending);
    p
}

impl Prepared {
    fn add_segment(&mut self, md: &str, html: bool, terms: &[(Regex, String, String)]) -> usize {
        let mut slots = Vec::new();
        let text = inline_to_target(md, html, terms, &mut slots, &mut self.hits);
        self.segments.push(text);
        self.slots.push(slots);
        self.segments.len() - 1
    }

    /// 引擎译文(与 segments 一一对应)→ 块 Markdown
    pub fn finish(&self, translated: &[String], html: bool) -> String {
        let back = |i: usize| -> String {
            let t = translated.get(i).map(String::as_str).unwrap_or(&self.segments[i]);
            if html { html_to_md(t, &self.slots[i]) } else { tokens_to_md(t, &self.slots[i]) }
        };
        let mut out: Vec<String> = Vec::new();
        for l in &self.lines {
            match l {
                Line::Keep(s) => out.push(s.clone()),
                Line::Seg { prefix, seg, suffix } => out.push(format!("{prefix}{}{suffix}", back(*seg))),
                Line::Row { lead, cells, trail } => {
                    let cells: Vec<String> = cells
                        .iter()
                        .map(|c| match c {
                            Cell::Keep(s) => s.clone(),
                            Cell::Seg { pad_l, seg, pad_r } => format!("{pad_l}{}{pad_r}", escape_pipes(&back(*seg))),
                        })
                        .collect();
                    out.push(format!("{lead}{}{trail}", cells.join("|")));
                }
            }
        }
        out.join("\n")
    }
}

// ---------- 行内:Markdown → 目标(HTML / token) ----------

fn esc_html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// 不译占位:HTML 用带 id 的 no-translate span(内容也放原文,引擎丢了 id 时按内容找回);token 用 [[N]]
fn opaque(slots: &mut Vec<String>, original: String, shown: &str, html: bool) -> String {
    slots.push(original);
    let k = slots.len() - 1;
    if html {
        format!("<span translate=\"no\" class=\"notranslate\" id=\"k{k}\">{}</span>", esc_html(shown))
    } else {
        format!("[[{k}]]")
    }
}

/// 普通文本:术语命中处换成「不译」占位,内容直接是译法(译后原样落在译文里)
fn text_with_terms(t: &str, html: bool, terms: &[(Regex, String, String)], slots: &mut Vec<String>, hits: &mut Vec<(String, String)>) -> String {
    let mut out = String::new();
    let mut last = 0;
    let mut spans: Vec<(usize, usize, usize)> = Vec::new(); // start, end, term idx
    for (ti, (re, _, _)) in terms.iter().enumerate() {
        for m in re.find_iter(t) {
            if !spans.iter().any(|(s, e, _)| m.start() < *e && *s < m.end()) {
                spans.push((m.start(), m.end(), ti));
            }
        }
    }
    spans.sort();
    for (s, e, ti) in spans {
        out.push_str(&plain(&t[last..s], html));
        let (_, term, tr) = &terms[ti];
        if !hits.iter().any(|(a, _)| a == term) {
            hits.push((term.clone(), tr.clone()));
        }
        out.push_str(&opaque(slots, tr.clone(), tr, html));
        last = e;
    }
    out.push_str(&plain(&t[last..], html));
    out
}

fn plain(s: &str, html: bool) -> String {
    if html { esc_html(s) } else { s.to_string() }
}

fn inline_to_target(md: &str, html: bool, terms: &[(Regex, String, String)], slots: &mut Vec<String>, hits: &mut Vec<(String, String)>) -> String {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_FOOTNOTES);
    let events: Vec<(Event, std::ops::Range<usize>)> = Parser::new_ext(md, opts).into_offset_iter().collect();
    // 只接受「单个段落」的解析结果;否则(内容本身像别的块结构)整段当纯文本
    let para_only = matches!(events.first(), Some((Event::Start(Tag::Paragraph), _)))
        && events.iter().filter(|(e, _)| matches!(e, Event::Start(Tag::Paragraph))).count() == 1;
    if !para_only {
        return text_with_terms(md, html, terms, slots, hits);
    }
    let mut out = String::new();
    let mut link_skip: usize = 0; // 图片内部事件跳过
    for (ev, range) in events {
        if link_skip > 0 {
            match ev {
                Event::Start(Tag::Image { .. }) => link_skip += 1,
                Event::End(TagEnd::Image) => link_skip -= 1,
                _ => {}
            }
            continue;
        }
        match ev {
            Event::Text(t) => out.push_str(&text_with_terms(&t, html, terms, slots, hits)),
            Event::Code(_) | Event::InlineHtml(_) | Event::Html(_) | Event::FootnoteReference(_) | Event::InlineMath(_) | Event::DisplayMath(_) => {
                let src = md[range].to_string();
                let shown = src.clone();
                out.push_str(&opaque(slots, src, &shown, html));
            }
            Event::SoftBreak | Event::HardBreak => out.push(' '),
            Event::Start(Tag::Strong) => out.push_str(if html { "<b>" } else { "**" }),
            Event::End(TagEnd::Strong) => out.push_str(if html { "</b>" } else { "**" }),
            Event::Start(Tag::Emphasis) => out.push_str(if html { "<i>" } else { "*" }),
            Event::End(TagEnd::Emphasis) => out.push_str(if html { "</i>" } else { "*" }),
            Event::Start(Tag::Strikethrough) => out.push_str(if html { "<s>" } else { "~~" }),
            Event::End(TagEnd::Strikethrough) => out.push_str(if html { "</s>" } else { "~~" }),
            Event::Start(Tag::Image { .. }) => {
                let src = md[range].to_string();
                let shown = src.clone();
                out.push_str(&opaque(slots, src, &shown, html));
                link_skip = 1;
            }
            Event::Start(Tag::Link { link_type, dest_url, title, id }) => {
                let tail = match link_type {
                    LinkType::Autolink | LinkType::Email => {
                        // <https://…>:整个当占位,结束事件不再输出
                        let src = md[range].to_string();
                        let shown = src.clone();
                        out.push_str(&opaque(slots, src, &shown, html));
                        link_skip = 0;
                        out.push('\u{0}'); // 标记:吞掉内部文本直到 End(Link)
                        continue;
                    }
                    LinkType::Reference | LinkType::Collapsed | LinkType::Shortcut
                    | LinkType::ReferenceUnknown | LinkType::CollapsedUnknown | LinkType::ShortcutUnknown => format!("][{id}]"),
                    _ if title.is_empty() => format!("]({dest_url})"),
                    _ => format!("]({dest_url} \"{}\")", title.replace('"', "\\\"")),
                };
                slots.push(tail);
                let k = slots.len() - 1;
                out.push_str(&if html { format!("<a href=\"k{k}\">") } else { "[".to_string() });
                if !html {
                    out.push_str(&format!("\u{1}{k}\u{1}"));
                }
            }
            Event::End(TagEnd::Link) => {
                if let Some(pos) = out.rfind('\u{0}') {
                    out.truncate(pos); // 自动链接:丢掉内部文本(占位已含原文)
                    continue;
                }
                if html {
                    out.push_str("</a>");
                } else if let Some(s) = out.rfind('\u{1}') {
                    // token 模式:[文本[[k]](k 号槽是「](url)」)
                    let open = out[..s].rfind('\u{1}').unwrap_or(s);
                    let k: String = out[open + 1..s].to_string();
                    out.replace_range(open..=s, "");
                    out.push_str(&format!("[[{k}]]"));
                }
            }
            _ => {}
        }
    }
    out
}

// ---------- 逆转:目标 → Markdown ----------

fn decode_entities(s: &str) -> String {
    static R: OnceLock<Regex> = OnceLock::new();
    let r = re(&R, r"&(#x[0-9a-fA-F]+|#[0-9]+|amp|lt|gt|quot|apos|nbsp|#39);");
    r.replace_all(s, |c: &regex::Captures| {
        let e = &c[1];
        match e {
            "amp" => "&".into(),
            "lt" => "<".into(),
            "gt" => ">".into(),
            "quot" => "\"".into(),
            "apos" | "#39" => "'".into(),
            "nbsp" => " ".into(),
            _ => {
                let n = if let Some(h) = e.strip_prefix("#x") { u32::from_str_radix(h, 16).ok() } else { e[1..].parse().ok() };
                n.and_then(char::from_u32).map(String::from).unwrap_or_default()
            }
        }
    })
    .into_owned()
}

/// 文本节点里的 Markdown 特殊字符转义(译文里出现的 * _ [ ] ` 不应变成格式)
fn esc_md(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '*' | '_' | '[' | ']' | '`' | '\\') {
            o.push('\\');
        }
        o.push(c);
    }
    o
}

/// 强调记号内侧的空白挪到外侧:`** 粗体 **` 不是合法强调
fn wrap_emph(out: &mut String, start: usize, mark: &str) {
    let inner = out[start..].to_string();
    let lead = &inner[..inner.len() - inner.trim_start().len()];
    let trail = &inner[inner.trim_end().len()..];
    let core = inner.trim();
    let rebuilt = if core.is_empty() { inner.clone() } else { format!("{lead}{mark}{core}{mark}{trail}") };
    out.truncate(start);
    out.push_str(&rebuilt);
}

fn html_to_md(html: &str, slots: &[String]) -> String {
    static TAG: OnceLock<Regex> = OnceLock::new();
    let tag = re(&TAG, r#"(?s)<(/?)([a-zA-Z][a-zA-Z0-9]*)([^>]*)>"#);
    static ID: OnceLock<Regex> = OnceLock::new();
    let id_re = re(&ID, r#"(?:id|href)\s*=\s*"k(\d+)""#);
    let mut out = String::new();
    // 打开的元素栈:(标签, 输出起点, 槽号)
    let mut stack: Vec<(String, usize, Option<usize>)> = Vec::new();
    let mut skip_depth = 0usize; // 不译 span 内部(原文由槽还原)
    let mut last = 0;
    let slot = |a: &str| id_re.captures(a).and_then(|c| c[1].parse::<usize>().ok()).filter(|k| *k < slots.len());
    for c in tag.captures_iter(html) {
        let m = c.get(0).unwrap();
        if skip_depth == 0 {
            out.push_str(&esc_md(&decode_entities(&html[last..m.start()])));
        }
        last = m.end();
        let closing = !c[1].is_empty();
        let name = c[2].to_lowercase();
        let attrs = &c[3];
        if skip_depth > 0 {
            if name == "span" {
                skip_depth = if closing { skip_depth - 1 } else { skip_depth + 1 };
            }
            continue;
        }
        if !closing {
            match name.as_str() {
                "span" => {
                    if let Some(k) = slot(attrs) {
                        out.push_str(&slots[k]);
                        if !attrs.trim_end().ends_with('/') {
                            skip_depth = 1;
                        }
                        continue;
                    }
                    stack.push((name, out.len(), None));
                }
                "b" | "strong" | "i" | "em" | "s" | "del" => stack.push((name, out.len(), None)),
                "a" => {
                    let k = slot(attrs);
                    out.push('[');
                    stack.push((name, out.len(), k));
                }
                "br" => out.push(' '),
                _ => {}
            }
            continue;
        }
        let Some(pos) = stack.iter().rposition(|(n, _, _)| *n == name || (name == "strong" && n == "b") || (name == "em" && n == "i")) else { continue };
        let (n, start, k) = stack.remove(pos);
        match n.as_str() {
            "b" | "strong" => wrap_emph(&mut out, start, "**"),
            "i" | "em" => wrap_emph(&mut out, start, "*"),
            "s" | "del" => wrap_emph(&mut out, start, "~~"),
            "a" => match k {
                Some(k) => out.push_str(&slots[k]),
                None => out.push(']'),
            },
            _ => {}
        }
    }
    if skip_depth == 0 {
        out.push_str(&esc_md(&decode_entities(&html[last..])));
    }
    // 引擎丢了 id 的不译 span:按原文内容兜底找回(内容就是原文,已经在 out 里了)
    out.trim().to_string()
}

fn tokens_to_md(text: &str, slots: &[String]) -> String {
    static R: OnceLock<Regex> = OnceLock::new();
    let r = re(&R, r"\[\[\s*(\d+)\s*\]\]");
    r.replace_all(text, |c: &regex::Captures| {
        c[1].parse::<usize>().ok().and_then(|k| slots.get(k)).cloned().unwrap_or_else(|| c[0].to_string())
    })
    .trim()
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terms(list: &[(&str, &str)]) -> Vec<(Regex, String, String)> {
        list.iter()
            .map(|(t, tr)| (Regex::new(&format!(r"(?i)\b{}\b", regex::escape(t))).unwrap(), t.to_string(), tr.to_string()))
            .collect()
    }

    /// 模拟引擎:不改动(identity),验证往返无损
    fn roundtrip(src: &str, html: bool) -> String {
        let p = prepare(src, html, &[]);
        p.finish(&p.segments.clone(), html)
    }

    #[test]
    fn inline_roundtrip_html() {
        let src = "Use **bold**, *italic*, ~~gone~~, `code()` and [a link](https://x.dev/a_b \"T\") here.";
        assert_eq!(roundtrip(src, true), src);
    }

    #[test]
    fn inline_roundtrip_tokens() {
        let src = "Use **bold**, `code()` and [a link](https://x.dev) here.";
        assert_eq!(roundtrip(src, false), src);
    }

    #[test]
    fn structure_prefixes_survive() {
        let src = "## A heading\n\n- item one\n- [x] task two\n  continued line\n\n> quoted\n> more\n\n1. first";
        let p = prepare(src, true, &[]);
        assert_eq!(p.segments.len(), 5, "{:?}", p.segments); // heading, 2 items(续行并入), quote(合并), first
        let out = p.finish(&p.segments.iter().map(|s| s.to_uppercase()).collect::<Vec<_>>(), true);
        assert!(out.starts_with("## A HEADING\n\n- ITEM ONE\n- [x] TASK TWO CONTINUED LINE"), "{out}");
        assert!(out.contains("> QUOTED MORE"), "{out}");
        assert!(out.ends_with("1. FIRST"), "{out}");
    }

    #[test]
    fn code_fences_and_tables() {
        let src = "| Name | Value |\n|---|:-:|\n| `a\\|b` | some text |\n\n```js\nconst x = 1;\n```";
        let p = prepare(src, true, &[]);
        assert_eq!(p.segments.len(), 4, "{:?}", p.segments);
        assert!(!p.segments.iter().any(|s| s.contains("const")));
        assert_eq!(p.finish(&p.segments.clone(), true), src);
    }

    #[test]
    fn engine_output_maps_back() {
        let p = prepare("Click **Save** to keep `config.json` in [docs](https://d.io).", true, &[]);
        // 模拟引擎:翻译文本、保留标签与 id(调换顺序也能还原)
        let fake = "<a href=\"k1\">文档</a>里点击<b>保存</b>以保留 <span translate=\"no\" class=\"notranslate\" id=\"k0\">`config.json`</span>。";
        assert_eq!(p.finish(&[fake.to_string()], true), "[文档](https://d.io)里点击**保存**以保留 `config.json`。");
    }

    #[test]
    fn glossary_terms_are_masked() {
        let t = terms(&[("hydration", "水合")]);
        let p = prepare("Hydration is slow.", true, &t);
        assert_eq!(p.hits, vec![("hydration".to_string(), "水合".to_string())]);
        assert!(p.segments[0].contains("notranslate"));
        let fake = p.segments[0].replace(" is slow.", "很慢。");
        assert_eq!(p.finish(&[fake], true), "水合很慢。");
    }

    #[test]
    fn emphasis_spacing_and_escaping() {
        let p = prepare("a **b** c", true, &[]);
        assert_eq!(p.finish(&["甲<b> 乙 </b>丙 *星*".to_string()], true), "甲 **乙** 丙 \\*星\\*");
    }

    #[test]
    fn heading_does_not_swallow_next_line_and_pipeless_tables() {
        let p = prepare("# Title\nbody text", true, &[]);
        assert_eq!(p.segments.len(), 2);
        let src = "a | b\n--|--\nx `y\\|z` | w";
        let p = prepare(src, true, &[]);
        assert_eq!(p.segments.len(), 4, "{:?}", p.segments);
        assert_eq!(p.finish(&p.segments.clone(), true), src);
    }

    #[test]
    fn hard_breaks_split_lines() {
        let src = "line one  \nline two\\\nline three";
        let p = prepare(src, true, &[]);
        assert_eq!(p.segments.len(), 3);
        assert_eq!(p.finish(&p.segments.clone(), true), src);
    }
}
