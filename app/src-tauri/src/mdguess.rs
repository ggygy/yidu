// 「格式:Markdown」时把粘贴来的原文尽量还原成 Markdown(从网页 / PDF / Word / 表格软件复制的纯文本)。
// 只动看得出结构的地方,其余原样:
// - 总是做(真 Markdown 里也安全):制表符分隔的行 → 表格;管道表格补分隔行;• ● ◦ ▪ 等符号 → `- `;
//   (1) / 1、/ ① → `1.`;列表打断段落时补空行。
// - 原文不像 Markdown 时才做(aggressive):空格对齐的多列 → 表格;独立短行 → 标题;整段缩进 / 像代码 → 围栏;
//   PDF 断行:连字符断词接回、短行 + 句末标点处切段。
// 围栏代码块内一律不动。
use regex::Regex;
use std::sync::OnceLock;

fn rx(cell: &'static OnceLock<Regex>, p: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(p).expect("内置正则"))
}

pub fn guess_markdown(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n").replace('\u{a0}', " ").replace(['\u{200b}', '\u{feff}'], "");
    let aggressive = !has_md_syntax(&text);

    // 切成「围栏代码」与「段落(空行分隔)」
    enum Part<'a> {
        Fence(Vec<&'a str>),
        Para(Vec<&'a str>),
    }
    let mut parts: Vec<Part> = Vec::new();
    let mut cur: Vec<&str> = Vec::new();
    let mut fence: Option<(String, Vec<&str>)> = None;
    for line in text.lines() {
        let t = line.trim_start();
        if let Some((mark, body)) = fence.as_mut() {
            body.push(line);
            if t.starts_with(mark.as_str()) {
                parts.push(Part::Fence(std::mem::take(body)));
                fence = None;
            }
            continue;
        }
        if t.starts_with("```") || t.starts_with("~~~") {
            if !cur.is_empty() {
                parts.push(Part::Para(std::mem::take(&mut cur)));
            }
            fence = Some((t[..3].to_string(), vec![line]));
            continue;
        }
        if line.trim().is_empty() {
            if !cur.is_empty() {
                parts.push(Part::Para(std::mem::take(&mut cur)));
            }
        } else {
            cur.push(line);
        }
    }
    if let Some((_, body)) = fence {
        parts.push(Part::Fence(body));
    }
    if !cur.is_empty() {
        parts.push(Part::Para(cur));
    }

    let lens: Vec<usize> = parts
        .iter()
        .map(|p| match p {
            Part::Para(l) => l.iter().map(|x| x.trim().chars().count()).sum(),
            Part::Fence(_) => 0,
        })
        .collect();
    let mut out: Vec<String> = Vec::new();
    for (i, p) in parts.iter().enumerate() {
        match p {
            Part::Fence(l) => out.push(l.join("\n")),
            Part::Para(l) => {
                let ctx = Ctx { aggressive, first: i == 0, next_len: lens.get(i + 1).copied() };
                out.push(convert_para(l, &ctx));
            }
        }
    }
    out.join("\n\n")
}

/// 已经写了 Markdown(围栏 / 链接 / 行内码 / 管道表 / 加粗 / # 标题 / 引用)就不做激进猜测
fn has_md_syntax(text: &str) -> bool {
    static M: OnceLock<Regex> = OnceLock::new();
    rx(&M, r"(?m)^\s*(```|~~~)|\[[^\]\n]+\]\([^)\s]+\)|`[^`\n]+`|^\s*\|.+\|\s*$|\*\*[^*\n]+\*\*|^#{1,6}\s+\S|^>\s").is_match(text)
}

struct Ctx {
    aggressive: bool,
    first: bool,
    /// 下一段的字数(没有下一段 = None):独立短行后面跟着更长的正文,才当标题
    next_len: Option<usize>,
}

fn convert_para(lines: &[&str], ctx: &Ctx) -> String {
    if let Some(t) = tab_table(lines).or_else(|| pipe_table(lines)) {
        return t;
    }
    if ctx.aggressive {
        if let Some(t) = space_table(lines) {
            return t;
        }
        if let Some(c) = code_block(lines) {
            return c;
        }
        if let Some(h) = heading(lines, ctx) {
            return h;
        }
    }
    let lines = lists(lines);
    if ctx.aggressive {
        return reflow(&lines);
    }
    lines.join("\n")
}

// ---------- 表格 ----------

fn esc_cell(s: &str) -> String {
    s.trim().replace('|', "\\|")
}

fn render_table(rows: Vec<Vec<String>>) -> String {
    let n = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    let line = |r: &[String]| {
        let mut cells: Vec<String> = r.iter().map(|c| esc_cell(c)).collect();
        cells.resize(n, String::new());
        format!("| {} |", cells.join(" | "))
    };
    let mut out = vec![line(&rows[0]), format!("|{}|", vec![" --- "; n].join("|"))];
    out.extend(rows[1..].iter().map(|r| line(r)));
    out.join("\n")
}

/// 从表格软件 / 网页表格复制的纯文本:每行都有制表符、列数一致(允许行尾空列)
fn tab_table(lines: &[&str]) -> Option<String> {
    if lines.len() < 2 || !lines.iter().all(|l| l.contains('\t')) {
        return None;
    }
    let rows: Vec<Vec<String>> = lines.iter().map(|l| l.trim_end().split('\t').map(String::from).collect()).collect();
    let n = rows[0].len();
    if n < 2 || rows.iter().any(|r| r.len() != n && r.len() + 1 != n && r.len() != n + 1) {
        return None;
    }
    Some(render_table(rows))
}

/// `| a | b |` 行但缺了分隔行:补上
fn pipe_table(lines: &[&str]) -> Option<String> {
    static SEP: OnceLock<Regex> = OnceLock::new();
    let sep = rx(&SEP, r"^\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?\s*$");
    if lines.len() < 2 || sep.is_match(lines[1]) || !lines.iter().all(|l| l.trim().starts_with('|') && l.trim().ends_with('|') && l.trim().len() > 2) {
        return None;
    }
    let rows: Vec<Vec<String>> = lines
        .iter()
        .map(|l| {
            let t = l.trim();
            t[1..t.len() - 1].split('|').map(|c| c.trim().to_string()).collect()
        })
        .collect();
    (rows[0].len() >= 2).then(|| render_table(rows))
}

/// 等宽对齐的列(两个以上空格分隔):至少 3 行、各行列数相同且 ≥ 2,且不是普通句子
fn space_table(lines: &[&str]) -> Option<String> {
    static GAP: OnceLock<Regex> = OnceLock::new();
    let gap = rx(&GAP, r" {2,}");
    if lines.len() < 3 {
        return None;
    }
    let rows: Vec<Vec<String>> = lines.iter().map(|l| gap.split(l.trim()).map(String::from).collect()).collect();
    let n = rows[0].len();
    if n < 2 || rows.iter().any(|r| r.len() != n) {
        return None;
    }
    // 每格都短(长句子之间偶尔有双空格的段落不算表)
    if rows.iter().flatten().any(|c| c.chars().count() > 60) {
        return None;
    }
    Some(render_table(rows))
}

// ---------- 代码 ----------

fn code_block(lines: &[&str]) -> Option<String> {
    static CODEY: OnceLock<Regex> = OnceLock::new();
    let codey = rx(
        &CODEY,
        r"(?:[;{}]\s*$|^\s*(?:\$ |>>> |#include|import |from \S+ import|def |fn |func |class |const |let |var |public |private |return\b|if \(|for \(|//|/\*|</?[a-z]+[ >]))",
    );
    let indented = lines.iter().all(|l| l.starts_with("    ") || l.starts_with('\t'));
    let bullet = lines.iter().any(|l| bullet_line(l).is_some() || ordered_line(l).is_some());
    if indented && !bullet {
        let cut = lines.iter().map(|l| if l.starts_with('\t') { 1 } else { l.len() - l.trim_start_matches(' ').len() }).min().unwrap_or(0);
        let body: Vec<&str> = lines.iter().map(|l| l.strip_prefix('\t').unwrap_or_else(|| &l[cut.min(l.len())..])).collect();
        return Some(format!("```\n{}\n```", body.join("\n")));
    }
    let hits = lines.iter().filter(|l| codey.is_match(l)).count();
    (lines.len() >= 2 && hits * 10 >= lines.len() * 7).then(|| format!("```\n{}\n```", lines.join("\n")))
}

// ---------- 标题 ----------

fn heading(lines: &[&str], ctx: &Ctx) -> Option<String> {
    static NUM: OnceLock<Regex> = OnceLock::new();
    static NUM1: OnceLock<Regex> = OnceLock::new();
    static CHAP: OnceLock<Regex> = OnceLock::new();
    let [line] = lines else { return None };
    let t = line.trim();
    let n = t.chars().count();
    let next = ctx.next_len?;
    if n == 0 || n > 80 || next <= n || bullet_line(t).is_some() || t.starts_with('#') {
        return None;
    }
    let last = t.chars().last()?;
    if ".。!！?？;；,，:：、)）\"”'’".contains(last) {
        return None;
    }
    let cjk = t.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c));
    let words: Vec<&str> = t.split_whitespace().collect();
    if !cjk && (words.len() > 12 || !t.chars().any(|c| c.is_alphabetic()) || t.starts_with(|c: char| c.is_ascii_lowercase())) {
        return None;
    }
    if cjk && n > 30 {
        return None;
    }
    let num = rx(&NUM, r"^(\d+(?:\.\d+)+)\.?\s+\S");
    let num1 = rx(&NUM1, r"^\d+\s+\S");
    let chap = rx(&CHAP, r"^(?:Chapter|CHAPTER|Part|PART|Appendix|APPENDIX|Section|SECTION)\s+\S|^第[一二三四五六七八九十百零\d]+[章部篇节]");
    let level = if let Some(c) = num.captures(t) {
        (c[1].split('.').count() + 1).min(4)
    } else if num1.is_match(t) || chap.is_match(t) {
        2
    } else if ctx.first {
        1
    } else if !cjk && t.chars().filter(|c| c.is_alphabetic()).all(|c| c.is_uppercase()) && t.chars().filter(|c| c.is_alphabetic()).count() >= 3 {
        2
    } else if !cjk {
        // Title Case:长于 3 个字母的词大多大写开头
        let long: Vec<&&str> = words.iter().filter(|w| w.chars().count() > 3).collect();
        let caps = long.iter().filter(|w| w.starts_with(|c: char| c.is_uppercase())).count();
        if long.is_empty() || caps * 10 < long.len() * 7 || words.len() > 10 {
            return None;
        }
        3
    } else {
        3
    };
    Some(format!("{} {}", "#".repeat(level), t))
}

// ---------- 列表 ----------

/// • ● ◦ 等符号开头 → (缩进层级, 正文)
fn bullet_line(l: &str) -> Option<(usize, &str)> {
    static B: OnceLock<Regex> = OnceLock::new();
    let b = rx(&B, r"^([ \t]*)(?:[•●◦○▪▫■□◆◇►▶‣⁃∙·]|o\t)\s*(\S.*)$");
    let c = b.captures(l)?;
    Some((indent_level(&c[1]), c.get(2)?.as_str()))
}

/// (1) / 1) / 1、/ 1） / ① 开头 → (缩进层级, 序号, 正文)
fn ordered_line(l: &str) -> Option<(usize, u32, &str)> {
    static O: OnceLock<Regex> = OnceLock::new();
    let o = rx(&O, r"^([ \t]*)(?:[(（](\d{1,3})[)）]|(\d{1,3})[、）]|([①-⑳]))\s*(\S.*)$");
    let c = o.captures(l)?;
    let n = if let Some(m) = c.get(2).or(c.get(3)) {
        m.as_str().parse().ok()?
    } else {
        c.get(4)?.as_str().chars().next()? as u32 - '①' as u32 + 1
    };
    Some((indent_level(&c[1]), n, c.get(5)?.as_str()))
}

fn indent_level(ws: &str) -> usize {
    ws.chars().map(|c| if c == '\t' { 2 } else { 1 }).sum::<usize>() / 2
}

fn is_md_list(l: &str) -> bool {
    static M: OnceLock<Regex> = OnceLock::new();
    rx(&M, r"^\s*(?:[-*+]|\d{1,3}[.)])\s+\S").is_match(l)
}

/// 段落之间的短横线(– —)只有两行以上都用它开头才当列表符号
fn dash_bullets(lines: &[&str]) -> bool {
    lines.iter().filter(|l| l.trim_start().starts_with("– ") || l.trim_start().starts_with("— ")).count() >= 2
}

fn lists(lines: &[&str]) -> Vec<String> {
    let dashes = dash_bullets(lines);
    let mut out: Vec<String> = Vec::new();
    let mut prev_list = false;
    for l in lines {
        let conv = if let Some((lv, rest)) = bullet_line(l) {
            Some(format!("{}- {rest}", "  ".repeat(lv)))
        } else if let Some((lv, n, rest)) = ordered_line(l) {
            Some(format!("{}{n}. {rest}", "   ".repeat(lv)))
        } else if dashes && (l.trim_start().starts_with("– ") || l.trim_start().starts_with("— ")) {
            let t = l.trim_start();
            Some(format!("- {}", t[t.find(' ').unwrap_or(0)..].trim()))
        } else {
            None
        };
        let is_list = conv.is_some() || is_md_list(l);
        // 普通行后面紧跟列表:补空行,免得有序列表被并进上一段
        if is_list && !prev_list && !out.is_empty() {
            out.push(String::new());
        }
        out.push(conv.unwrap_or_else(|| l.to_string()));
        prev_list = is_list || (prev_list && l.starts_with([' ', '\t']));
    }
    out
}

// ---------- PDF 断行 ----------

fn reflow(lines: &[String]) -> String {
    if lines.len() < 2 || lines.iter().any(|l| l.is_empty() || is_md_list(l)) {
        return lines.join("\n");
    }
    let max = lines.iter().map(|l| l.trim_end().chars().count()).max().unwrap_or(0);
    let mut out = String::new();
    for (i, l) in lines.iter().enumerate() {
        let l = l.trim_end();
        let Some(next) = lines.get(i + 1) else {
            out.push_str(l);
            break;
        };
        let next_first = next.trim_start().chars().next().unwrap_or(' ');
        // 断词:「trans-\nlation」→「translation」
        if l.ends_with('-') && l.chars().rev().nth(1).is_some_and(|c| c.is_ascii_lowercase()) && next_first.is_ascii_lowercase() {
            out.push_str(&l[..l.len() - 1]);
            continue;
        }
        out.push_str(l);
        let ends_sentence = l.ends_with(['.', '!', '?', ':', '。', '！', '？', '"', '”']);
        let short = max >= 40 && l.chars().count() * 10 < max * 7;
        if ends_sentence && short && (next_first.is_uppercase() || next_first.is_ascii_digit() || "\"“(".contains(next_first)) {
            out.push_str("\n\n");
        } else {
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_separated_rows_become_a_table() {
        let md = guess_markdown("Name\tAge\tCity\nAlice\t30\tParis\nBob\t25\tBerlin | DE");
        assert_eq!(md, "| Name | Age | City |\n| --- | --- | --- |\n| Alice | 30 | Paris |\n| Bob | 25 | Berlin \\| DE |");
    }

    #[test]
    fn space_aligned_columns_become_a_table() {
        let md = guess_markdown("Intro text that explains the table below in a sentence.\n\nCommand      Purpose\nnpm ci       Install deps\nnpm test     Run tests");
        assert!(md.ends_with("| Command | Purpose |\n| --- | --- |\n| npm ci | Install deps |\n| npm test | Run tests |"), "{md}");
    }

    #[test]
    fn pipe_rows_get_a_separator() {
        let md = guess_markdown("# T\n\n| a | b |\n| 1 | 2 |");
        assert_eq!(md, "# T\n\n| a | b |\n| --- | --- |\n| 1 | 2 |");
    }

    #[test]
    fn bullets_and_numbering() {
        let md = guess_markdown("Steps:\n• Open the app\n\t◦ Click Settings\n• Done\n\n(1) first\n(2) second\n\n① one\n② two");
        assert_eq!(md, "Steps:\n\n- Open the app\n  - Click Settings\n- Done\n\n1. first\n2. second\n\n1. one\n2. two");
    }

    #[test]
    fn headings_are_guessed_conservatively() {
        let md = guess_markdown(
            "Getting Started With Tauri\n\nThis guide walks you through creating your first app in a few minutes.\n\n2.1 Install the CLI\n\nRun the installer and follow the prompts until it finishes.\n\nJust a sentence.\n\nAnother paragraph that is longer than the previous one by a lot.",
        );
        let lines: Vec<&str> = md.split("\n\n").collect();
        assert_eq!(lines[0], "# Getting Started With Tauri");
        assert_eq!(lines[2], "### 2.1 Install the CLI");
        assert_eq!(lines[4], "Just a sentence.", "带句号的短行不是标题");
    }

    #[test]
    fn last_line_and_lowercase_lines_are_not_headings() {
        let md = guess_markdown("intro words here\n\nA longer paragraph of normal prose follows here.\n\nThe End");
        assert!(!md.contains('#'), "{md}");
    }

    #[test]
    fn indented_and_code_like_paragraphs_get_fenced() {
        let md = guess_markdown("Example usage of the tool:\n\n    cargo build\n    cargo test\n\nfn main() {\n    println!(\"hi\");\n}");
        assert!(md.contains("```\ncargo build\ncargo test\n```"), "{md}");
        assert!(md.ends_with("```\nfn main() {\n    println!(\"hi\");\n}\n```"), "{md}");
    }

    #[test]
    fn pdf_line_breaks_are_repaired() {
        let src = "The quick brown fox jumps over the lazy dog and keeps on run-\nning through the field until the very end of the day.\nShort line ends.\nNext paragraph starts here with more words to fill the line up.";
        let md = guess_markdown(src);
        assert!(md.contains("keeps on running through"), "{md}");
        assert!(md.contains("Short line ends.\n\nNext paragraph"), "{md}");
    }

    #[test]
    fn word_bullets_inside_converted_markdown() {
        // htmlmd.ts 转出的 Word 粘贴:列表符号还是「·」文本
        assert_eq!(guess_markdown("**Report**\n\n· First point\n· Second\n\nSee [site](https://a.b)"), "**Report**\n\n- First point\n- Second\n\nSee [site](https://a.b)");
    }

    #[test]
    fn real_markdown_is_left_alone() {
        let src = "# Title\n\nSome text with a [link](https://x.dev).\n\nUsage\n\n- a\n- b\n\n```\nCommand      Purpose\nx            y\nz            w\n```";
        assert_eq!(guess_markdown(src), src);
    }
}
