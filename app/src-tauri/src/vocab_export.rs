// 生词本导出:CSV(Excel / 表格软件,带 BOM)与 Anki 文本导入格式(制表符分隔:正面 / 背面 / 标签)。
// 只做纯格式化;写文件与选目录在 commands::vocab_export。
use crate::db::VocabEntryRow;

pub struct Entry {
    pub row: VocabEntryRow,
    pub examples: Vec<String>,
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

pub fn to_csv(entries: &[Entry]) -> String {
    let mut out = String::from("\u{feff}word,phonetic,definition,forms,source,examples,added\n");
    for e in entries {
        let r = &e.row;
        let cols = [
            r.lemma.clone(),
            r.phonetic.clone(),
            r.definition.clone(),
            r.forms.replace(',', " "),
            r.source.clone(),
            e.examples.join("\n"),
            ymd(r.created_at, "-"),
        ];
        out.push_str(&cols.iter().map(|c| csv_field(c)).collect::<Vec<_>>().join(","));
        out.push('\n');
    }
    out
}

fn html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// 一个 Anki 字段:转义 HTML,换行变 <br>,制表符变空格(制表符是分隔符)
fn anki_field(s: &str) -> String {
    html(s).replace('\t', " ").replace("\r\n", "<br>").replace(['\n', '\r'], "<br>")
}

pub fn to_anki(entries: &[Entry]) -> String {
    let mut out = String::from("#separator:tab\n#html:true\n#tags column:3\n");
    for e in entries {
        let r = &e.row;
        let mut back = String::new();
        if !r.phonetic.is_empty() {
            back.push_str(&format!("/{}/<br>", anki_field(&r.phonetic)));
        }
        back.push_str(&anki_field(&r.definition));
        for ex in &e.examples {
            back.push_str(&format!("<br><br><i>{}</i>", anki_field(ex)));
        }
        out.push_str(&format!("{}\t{}\tyidu\n", anki_field(&r.lemma), back));
    }
    out
}

/// unix 秒 → YYYY{sep}MM{sep}DD(UTC;导出文件名、CSV 日期列用,不需要时区精度)
pub fn ymd(ts: i64, sep: &str) -> String {
    // Howard Hinnant 的 civil_from_days
    let z = ts.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{sep}{m:02}{sep}{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(lemma: &str, def: &str, examples: &[&str]) -> Entry {
        Entry {
            row: VocabEntryRow {
                id: 1,
                lemma: lemma.into(),
                phonetic: "rʌn".into(),
                definition: def.into(),
                source: "youdao".into(),
                created_at: 1_764_720_000, // 2025-12-03
                examples: examples.len() as i64,
                forms: "running,ran".into(),
                due_at: None,
            },
            examples: examples.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn dates() {
        assert_eq!(ymd(0, "-"), "1970-01-01");
        assert_eq!(ymd(1_764_720_000, ""), "20251203");
        assert_eq!(ymd(951_782_400, "-"), "2000-02-29");
    }

    #[test]
    fn csv_quotes_and_bom() {
        let s = to_csv(&[entry("run", "v. 跑, 运行", &["He said \"run\".", "She ran."])]);
        assert!(s.starts_with('\u{feff}'));
        assert_eq!(
            s.trim_start_matches('\u{feff}').split_once('\n').unwrap().1,
            "run,rʌn,\"v. 跑, 运行\",running ran,youdao,\"He said \"\"run\"\".\nShe ran.\",2025-12-03\n"
        );
    }

    #[test]
    fn anki_escapes_and_has_three_columns() {
        let s = to_anki(&[entry("run", "v. 跑\n<n.> 跑步", &["a\tb <i>c</i>"])]);
        let line = s.lines().find(|l| !l.starts_with('#')).unwrap();
        let cols: Vec<&str> = line.split('\t').collect();
        assert_eq!(cols.len(), 3);
        assert_eq!(cols[0], "run");
        assert_eq!(cols[1], "/rʌn/<br>v. 跑<br>&lt;n.&gt; 跑步<br><br><i>a b &lt;i&gt;c&lt;/i&gt;</i>");
        assert_eq!(cols[2], "yidu");
    }
}
