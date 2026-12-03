# 14-fixtures:词典 / 机翻接口解析器单测样本

配套 `research/14-mt-engines.md`。抓取日期 2026-12-03。

| 目录 | 来源 | 说明 |
|---|---|---|
| `bing/html/*.html` | **实测**,`GET https://cn.bing.com/dict/search?mkt=zh-cn&setlang=zh-hans&q=<word>` | 整页 180~950KB,只保留 `.qdef` 子树(词头/音标/发音/义项/词形),已剥掉 `h=` 埋点属性和 `&FORM=BDVSP6&cc=cn`;`miss_zzxqvbn.html` 是未收录页的 `.no_results` 块 |
| `bing/api-v6-disabled.json` | **实测**,`/api/v6/dictionarywords/search`(HTTP 403) | JSON API 已关停的响应体,用于识别"接口死了"而不是"词没收录" |
| `gtx/*.json` | **实测**,`translate.googleapis.com/translate_a/single?client=gtx&dt=t&dt=bd&dj=1` 与 `translate_a/t?format=html` | `bd_take.json` / `bd_went.json` 的 `terms`/`entry` 已截短;`bd_*_no_dict` / `bd_miss_*` 是无 `dict` 字段的形态(生僻词 / 不存在的词,注意 miss 时 `sentences[0].trans` 仍是乱译的"唷唷") |
| `microsoft/*.json` | **实测**,`api-edge.cognitive.microsofttranslator.com` 无 token 时的 401 | 未拿到 token,无成功样本 |
| `doc-samples/*.json` | **非实测**,按官方文档 / README 的字段形态构造 | DeepL、DeepLX、Azure Translator、Google Cloud v2;译文内容是示意,字段路径与官方一致。`azure_dictionary_lookup_200.json` 取自官方文档 fly→es 示例;`azure_dictionary_lookup_miss.json` 为推断形态(空 `translations`),拿到 key 后需实测替换 |

解析器单测建议:Bing HTML 用 `scraper` crate 选择器跑 `bing/html/*`;gtx 用 `serde_json` 跑 `gtx/*`;`doc-samples/*` 只验证结构体反序列化,不断言译文。
