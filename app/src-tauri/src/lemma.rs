// 词形还原(查词卡「running → run」):不引 NLP 依赖,三路信号按可信度排序
// 1. 词典自己说的:有道义项里的「（run 的现在分词）」(最可信,连词头都给了)
// 2. 不规则表:went → go、children → child、better → good …
// 3. 后缀规则:-ies/-ied → y、-es/-s、-ed/-ing(双写辅音、补 e)、-er/-est;只产候选,由词典命中来确认
use regex::Regex;
use std::sync::OnceLock;

/// 不规则词形 → 词头(动词过去式 / 过去分词、名词复数、形容词比较级)
const IRREGULAR: &[(&str, &str)] = &[
    // 动词
    ("am", "be"), ("is", "be"), ("are", "be"), ("was", "be"), ("were", "be"), ("been", "be"), ("being", "be"),
    ("has", "have"), ("had", "have"), ("having", "have"), ("does", "do"), ("did", "do"), ("done", "do"),
    ("went", "go"), ("gone", "go"), ("goes", "go"), ("ate", "eat"), ("eaten", "eat"),
    ("arose", "arise"), ("arisen", "arise"), ("awoke", "awake"), ("awoken", "awake"),
    ("bore", "bear"), ("borne", "bear"), ("beat", "beat"), ("beaten", "beat"), ("became", "become"),
    ("began", "begin"), ("begun", "begin"), ("bent", "bend"), ("bet", "bet"), ("bit", "bite"), ("bitten", "bite"),
    ("bled", "bleed"), ("blew", "blow"), ("blown", "blow"), ("broke", "break"), ("broken", "break"),
    ("bred", "breed"), ("brought", "bring"), ("built", "build"), ("burnt", "burn"), ("burst", "burst"),
    ("bought", "buy"), ("caught", "catch"), ("chose", "choose"), ("chosen", "choose"), ("clung", "cling"),
    ("came", "come"), ("crept", "creep"), ("dealt", "deal"), ("dug", "dig"), ("drew", "draw"), ("drawn", "draw"),
    ("dreamt", "dream"), ("drank", "drink"), ("drunk", "drink"), ("drove", "drive"), ("driven", "drive"),
    ("dwelt", "dwell"), ("fell", "fall"), ("fallen", "fall"), ("fed", "feed"), ("felt", "feel"), ("fought", "fight"),
    ("found", "find"), ("fled", "flee"), ("flung", "fling"), ("flew", "fly"), ("flown", "fly"), ("forbade", "forbid"),
    ("forbidden", "forbid"), ("forgot", "forget"), ("forgotten", "forget"), ("forgave", "forgive"), ("forgiven", "forgive"),
    ("froze", "freeze"), ("frozen", "freeze"), ("got", "get"), ("gotten", "get"), ("gave", "give"), ("given", "give"),
    ("ground", "grind"), ("grew", "grow"), ("grown", "grow"), ("hung", "hang"), ("heard", "hear"), ("hid", "hide"),
    ("hidden", "hide"), ("held", "hold"), ("kept", "keep"), ("knelt", "kneel"), ("knew", "know"), ("known", "know"),
    ("laid", "lay"), ("led", "lead"), ("leant", "lean"), ("leapt", "leap"), ("learnt", "learn"), ("left", "leave"),
    ("lent", "lend"), ("lay", "lie"), ("lain", "lie"), ("lit", "light"), ("lost", "lose"), ("made", "make"),
    ("meant", "mean"), ("met", "meet"), ("mistook", "mistake"), ("mistaken", "mistake"), ("paid", "pay"),
    ("proven", "prove"), ("quit", "quit"), ("rode", "ride"), ("ridden", "ride"), ("rang", "ring"), ("rung", "ring"),
    ("rose", "rise"), ("risen", "rise"), ("ran", "run"), ("said", "say"), ("saw", "see"), ("seen", "see"),
    ("sought", "seek"), ("sold", "sell"), ("sent", "send"), ("shook", "shake"), ("shaken", "shake"), ("shone", "shine"),
    ("shot", "shoot"), ("shown", "show"), ("shrank", "shrink"), ("shrunk", "shrink"), ("sang", "sing"), ("sung", "sing"),
    ("sank", "sink"), ("sunk", "sink"), ("sat", "sit"), ("slept", "sleep"), ("slid", "slide"), ("slung", "sling"),
    ("smelt", "smell"), ("spoke", "speak"), ("spoken", "speak"), ("sped", "speed"), ("spelt", "spell"), ("spent", "spend"),
    ("spilt", "spill"), ("spun", "spin"), ("spat", "spit"), ("split", "split"), ("spoilt", "spoil"), ("sprang", "spring"),
    ("sprung", "spring"), ("stood", "stand"), ("stole", "steal"), ("stolen", "steal"), ("stuck", "stick"), ("stung", "sting"),
    ("stank", "stink"), ("strode", "stride"), ("struck", "strike"), ("strove", "strive"), ("striven", "strive"),
    ("swore", "swear"), ("sworn", "swear"), ("swept", "sweep"), ("swam", "swim"), ("swum", "swim"), ("swung", "swing"),
    ("took", "take"), ("taken", "take"), ("taught", "teach"), ("tore", "tear"), ("torn", "tear"), ("told", "tell"),
    ("thought", "think"), ("threw", "throw"), ("thrown", "throw"), ("trod", "tread"), ("trodden", "tread"),
    ("understood", "understand"), ("underwent", "undergo"), ("undergone", "undergo"), ("undertook", "undertake"),
    ("undertaken", "undertake"), ("woke", "wake"), ("woken", "wake"), ("wore", "wear"), ("worn", "wear"),
    ("wove", "weave"), ("woven", "weave"), ("wept", "weep"), ("won", "win"), ("wound", "wind"), ("withdrew", "withdraw"),
    ("withdrawn", "withdraw"), ("wrung", "wring"), ("wrote", "write"), ("written", "write"), ("overcame", "overcome"),
    ("overtook", "overtake"), ("overtaken", "overtake"), ("forecast", "forecast"), ("foresaw", "foresee"), ("foreseen", "foresee"),
    ("dying", "die"), ("lying", "lie"), ("tying", "tie"),
    // 名词复数
    ("children", "child"), ("men", "man"), ("women", "woman"), ("people", "person"), ("feet", "foot"),
    ("teeth", "tooth"), ("geese", "goose"), ("mice", "mouse"), ("lice", "louse"), ("oxen", "ox"), ("dice", "die"),
    ("analyses", "analysis"), ("bases", "basis"), ("crises", "crisis"), ("theses", "thesis"), ("hypotheses", "hypothesis"),
    ("diagnoses", "diagnosis"), ("criteria", "criterion"), ("phenomena", "phenomenon"), ("data", "datum"),
    ("media", "medium"), ("curricula", "curriculum"), ("bacteria", "bacterium"), ("indices", "index"),
    ("matrices", "matrix"), ("vertices", "vertex"), ("appendices", "appendix"), ("cacti", "cactus"), ("fungi", "fungus"),
    ("nuclei", "nucleus"), ("radii", "radius"), ("stimuli", "stimulus"), ("alumni", "alumnus"), ("formulae", "formula"),
    ("lives", "life"), ("wives", "wife"), ("knives", "knife"), ("leaves", "leaf"), ("halves", "half"), ("selves", "self"),
    ("shelves", "shelf"), ("wolves", "wolf"), ("thieves", "thief"), ("loaves", "loaf"), ("calves", "calf"),
    // 形容词 / 副词比较级
    ("better", "good"), ("best", "good"), ("worse", "bad"), ("worst", "bad"), ("more", "much"), ("most", "much"),
    ("less", "little"), ("least", "little"), ("further", "far"), ("furthest", "far"), ("farther", "far"), ("farthest", "far"),
    ("elder", "old"), ("eldest", "old"),
];

/// 规则不应碰的词(以 -s/-ed/-ing/-er 结尾但本身就是词头)
const KEEP: &[&str] = &[
    "is", "was", "has", "this", "his", "its", "us", "yes", "news", "series", "species", "means", "lens", "bus", "gas",
    "plus", "thus", "always", "perhaps", "whereas", "across", "unless", "less", "process", "access", "address",
    "success", "business", "class", "glass", "grass", "pass", "mass", "boss", "loss", "miss", "kiss", "cross", "press",
    "analysis", "basis", "crisis", "thesis", "axis", "status", "virus", "campus", "bonus", "focus", "bias", "canvas",
    "need", "speed", "feed", "seed", "weed", "bleed", "breed", "deed", "red", "bed", "shed", "wed", "led", "fed",
    "hundred", "sacred", "naked", "wicked", "rugged", "ragged", "kindred", "indeed", "embed", "proceed", "succeed",
    "exceed", "bring", "thing", "king", "ring", "sing", "spring", "string", "swing", "wing", "sting", "nothing",
    "something", "anything", "everything", "morning", "evening", "ceiling", "during", "pudding", "wedding",
    "never", "ever", "over", "under", "after", "water", "paper", "other", "either", "neither", "whether", "rather",
    "together", "however", "number", "member", "order", "power", "letter", "matter", "computer", "user", "server",
    "layer", "finger", "hunger", "anger", "danger", "summer", "winter", "father", "mother", "brother", "sister",
    "interest", "forest", "test", "best", "rest", "nest", "west", "guest", "chest", "request", "honest", "modest",
];

fn irregular(word: &str) -> Option<&'static str> {
    IRREGULAR.iter().find(|(f, _)| *f == word).map(|(_, l)| *l)
}

fn is_vowel(c: char) -> bool {
    matches!(c, 'a' | 'e' | 'i' | 'o' | 'u')
}

/// 规则候选(按可能性排序,不含原词;只是候选,要词典确认)
pub fn candidates(word: &str) -> Vec<String> {
    let w = word.trim().to_lowercase();
    let mut out: Vec<String> = Vec::new();
    let mut push = |s: String| {
        if s.len() >= 2 && s != w && !out.contains(&s) {
            out.push(s);
        }
    };
    if let Some(l) = irregular(&w) {
        push(l.to_string());
        return out;
    }
    if w.len() < 4 || KEEP.contains(&w.as_str()) || !w.chars().all(|c| c.is_ascii_alphabetic()) {
        return out;
    }
    let stem = |n: usize| w[..w.len() - n].to_string();
    // 双写辅音还原:running → runn → run;stopped → stopp → stop
    let undouble = |s: &str| -> Option<String> {
        let b = s.as_bytes();
        let n = b.len();
        (n >= 3 && b[n - 1] == b[n - 2] && !is_vowel(b[n - 1] as char) && !matches!(b[n - 1], b'l' | b's' | b'z' | b'f'))
            .then(|| s[..n - 1].to_string())
    };
    if let Some(s) = w.strip_suffix("ies") {
        push(format!("{s}y"));
    } else if let Some(s) = w.strip_suffix("ves") {
        push(format!("{s}f"));
        push(format!("{s}fe"));
    } else if w.ends_with("ses") || w.ends_with("xes") || w.ends_with("zes") || w.ends_with("ches") || w.ends_with("shes") || w.ends_with("oes") {
        push(stem(2));
        push(stem(1));
    } else if w.ends_with('s') && !w.ends_with("ss") && !w.ends_with("us") && !w.ends_with("is") {
        push(stem(1));
    }
    if let Some(s) = w.strip_suffix("ied") {
        push(format!("{s}y"));
    } else if let Some(s) = w.strip_suffix("ed") {
        if let Some(u) = undouble(s) {
            push(u);
        }
        push(format!("{s}e"));
        push(s.to_string());
    }
    if let Some(s) = w.strip_suffix("ing") {
        if s.len() >= 2 {
            if let Some(u) = undouble(s) {
                push(u);
            }
            push(s.to_string());
            push(format!("{s}e"));
        }
    }
    for suf in ["est", "er"] {
        if let Some(s) = w.strip_suffix(suf) {
            if let Some(s) = s.strip_suffix('i') {
                push(format!("{s}y"));
            } else {
                if let Some(u) = undouble(s) {
                    push(u);
                }
                push(s.to_string());
                push(format!("{s}e"));
            }
            break;
        }
    }
    out
}

fn marker_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        // 有道「（go 的过去式）」/ 必应「“go”的过去式」
        Regex::new(r#"(?:[（(]\s*([A-Za-z][A-Za-z'-]*)\s*|[“"]([A-Za-z][A-Za-z'-]*)[”"]\s*)的\s*(过去式和过去分词|过去式|过去分词|现在分词|第三人称单数|复数形式|复数|比较级|最高级)"#)
            .expect("内置正则")
    })
}

/// 词典义项里的词形说明:有道「v. 去（go 的过去式）」/ 必应「“go”的过去式」→ Some("go")
pub fn from_gloss(gloss: &str) -> Option<String> {
    marker_re().captures(gloss).and_then(|c| c.get(1).or(c.get(2))).map(|m| m.as_str().to_lowercase())
}

/// 一组义项里是否以「某词的变形」为主(≥ 一半义项带词形说明):以此决定查词卡默认展示词头
pub fn lemma_from_senses(word: &str, glosses: &[&str]) -> Option<(String, bool)> {
    let w = word.to_lowercase();
    let hits: Vec<String> = glosses.iter().filter_map(|g| from_gloss(g)).filter(|l| *l != w).collect();
    let lemma = hits.first()?.clone();
    let dominant = hits.len() * 2 >= glosses.len();
    Some((lemma, dominant))
}

/// 不规则表直查(查词时无需网络确认)
pub fn irregular_lemma(word: &str) -> Option<String> {
    irregular(&word.to_lowercase()).filter(|l| *l != word).map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn irregular_forms() {
        assert_eq!(candidates("went"), vec!["go"]);
        assert_eq!(candidates("Children"), vec!["child"]);
        assert_eq!(candidates("better"), vec!["good"]);
        assert_eq!(irregular_lemma("ran").as_deref(), Some("run"));
    }

    #[test]
    fn suffix_rules() {
        assert_eq!(candidates("running")[0], "run");
        assert_eq!(candidates("studies")[0], "study");
        assert_eq!(candidates("studied")[0], "study");
        assert_eq!(candidates("stopped")[0], "stop");
        assert!(candidates("making").contains(&"make".to_string()));
        assert!(candidates("loved").contains(&"love".to_string()));
        assert!(candidates("watches").contains(&"watch".to_string()));
        assert!(candidates("cats").contains(&"cat".to_string()));
        assert!(candidates("happier").contains(&"happy".to_string()));
        assert!(candidates("bigger").contains(&"big".to_string()));
        assert!(candidates("knives").contains(&"knife".to_string()));
    }

    #[test]
    fn keeps_base_words() {
        for w in ["process", "thing", "need", "water", "series", "analysis", "bus", "us", "go"] {
            assert!(candidates(w).is_empty(), "{w} 不应产生候选:{:?}", candidates(w));
        }
    }

    #[test]
    fn youdao_gloss_markers() {
        assert_eq!(from_gloss("去，走（go 的过去式）").as_deref(), Some("go"));
        assert_eq!(from_gloss("跑；运转(run的现在分词)").as_deref(), Some("run"));
        assert_eq!(from_gloss("研究（study 的复数）").as_deref(), Some("study"));
        assert_eq!(from_gloss("建筑物"), None);
        // went:全部义项都是变形 → 默认词头;running:有 adj./n. 独立义项,仍按一半阈值判定
        assert_eq!(lemma_from_senses("went", &["去，走（go 的过去式）"]), Some(("go".into(), true)));
        assert_eq!(
            lemma_from_senses("running", &["连续的；流动的", "运转；赛跑", "跑；运转（run 的现在分词）"]),
            Some(("run".into(), false))
        );
    }
}
