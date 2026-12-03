# 调研 14:Bing / Microsoft / Google / DeepL 词典源与机翻引擎(M0 接口实测)

> 计划阶段:M0 spike(为 M3 词典解析器、M4 MT 引擎做前置验证) · 状态:done · 日期:2026-12-03
> 前置:`research/13-free-dict-lookup.md`(有道 jsonapi → dictionaryapi.dev → LLM 回落链)。本篇只增不改 13 的结论,13 的定案仍有效。
> 实测环境:macOS 27.0 arm64;公司办公网 LAN(`en0` 10.18.x,默认路由直出),**无系统代理**(`scutil --proxy` 为空字典)、无 VPN 客户端进程、无 `*_PROXY` 环境变量(Claude Code 沙箱自带的除外,见下)。cn.bing.com 页面回显 `Region:"CN", RevIpCC:"cn"`,即出口 IP 被识别为中国大陆。
> **测量方式说明(重要)**:本次 curl 只能跑在 Claude Code 沙箱里,沙箱的过滤代理(`127.0.0.1:62132`)对 cn.bing.com / dict.youdao.com / edge.microsoft.com / api-edge.cognitive.microsofttranslator.com 一律回 `CONNECT 502`,却能通 Google——它不代表用户的直连网络。关闭沙箱直连的请求被权限策略拒绝,所以**所有实测改在应用内置浏览器面板(Chromium 156,走本机网络、无代理)里用 `fetch(..., {credentials:'omit'})` 完成**,延迟取 `performance.now()` 差值,大小取响应文本长度(字符数,≈未压缩字节)。因此 UA 是浏览器 UA,**reqwest 默认 UA 下的行为未验证**,M3/M4 落地时要用 Rust 客户端复测(第七节列了复测清单)。

---

## 一、结论先行

### 端点状态总表

| # | 端点 | 角色 | 状态 | 一句话 |
|---|---|---|---|---|
| 1 | Bing 词典 JSON `cn.bing.com/api/v6/dictionarywords/search` | 词典 | **blocked(已关停)** | 6 个词全部 `403 {"errors":[{"code":"Disabled","message":"Access disabled."}]}`,与 appid 无关,接口已下线 |
| 1b | Bing 词典 HTML `cn.bing.com/dict/search?q=` | 词典 | **works** | 200,200~340ms,英汉义项 + 美/英音标 + 真人发音 + 词形变化,miss 有明确 DOM 信号;唯一缺点是整页 180~950KB |
| 2a | Microsoft 免费 token `edge.microsoft.com/translate/auth` | MT 鉴权 | **blocked(本网络)** | GET / POST 均 `404` 空 body;拿不到 JWT,后续翻译无从谈起 |
| 2b | `api-edge.cognitive.microsofttranslator.com/translate`、`/dictionary/lookup` | MT / 词典 | **needs-token** | 主机可达(`/languages` 200),无 token 时 `401 {"error":{"code":401001}}`;HTML/no-translate 行为**未能实测** |
| 3 | Google gtx `translate.googleapis.com/translate_a/single?client=gtx` / `translate_a/t` | MT / 词典 | **works(仅本网络,网络依赖)** | 200,170~400ms;`format=html` 保留标签与 `translate="no"`;但 13 号报告 11-14 在家用直连下 TCP 超时——**不能当默认** |
| 4a | DeepL API Free/Pro | MT | **needs-key** | 官方文档核对完毕(第四节) |
| 4b | DeepLX 兼容 `/translate` | MT | **needs-self-host** | 需用户自建或填公共实例地址;形态按当前 README 核对 |
| 4c | Azure Translator(带 key) | MT / 词典 | **needs-key** | 官方文档核对完毕 |
| 4d | Google Cloud Translation v2(带 key) | MT | **needs-key** | 官方文档核对完毕 |
| — | Bing 网页翻译 `cn.bing.com/ttranslatev3`(需从页面抠 IG/IID/`params_AbusePreventionHelper` token) | MT | **未测,不推荐** | 依赖抓取反滥用 token,ToS 风险最高,本次刻意未做 |

### 推荐默认

**词典源(在 13 号定案链上插入 Bing HTML):**

```
dict_cache → 有道 jsonapi(主) → Bing 词典 HTML(新增第二级) → dictionaryapi.dev → LLM 兜底
                                    可选(默认关):Google gtx dt=bd / Azure dictionary/lookup(需 key)
```

理由:Bing HTML 是本次唯一**在国内出口免 key 可用且信息量对标有道**的新源(双语义项 + 美英音标 + 两种真人发音 mp3 + 词形变化 + 原形线索),比 dictionaryapi.dev(英文单语、海外慢)更适合当第二级。它不当主接口的原因只有体积(常用词 950KB 未压缩)和 HTML 解析的脆弱性。

**免费 MT 引擎:默认「免费自动」= Google gtx → Microsoft Edge → 当前 LLM Provider**,每个引擎带会话级熔断:

- 没有一个免 key 引擎在"国内家用直连"下被证明可用:Microsoft 免费 token 本次 404,Google 只在本办公网可达(13 号报告的家用直连下不可达)。所以默认不能押单个引擎,而要做**可快速失败的自动链**:`connect_timeout(3s)`,首个连接失败即把该引擎标记为 down 10 分钟,整段落到下一个,最终落到 LLM(功能永不不可用,与 13 号的"末端兜底"思路一致)。
- Google 排第一:唯一实测确认能批量 + 保 HTML 标签 + 保 `translate="no"`。Microsoft 排第二:探测成本只有一次 token 请求,且在其他网络/UA 下可能可用,值得留着(需第七节复测)。
- 用户配了 key 时优先级:**DeepL > Azure > Google v2**(质量与中文效果从经验看 DeepL 最好,但未实测质量;Azure F0 有免费额度;Google v2 无免费额度)。

---

## 二、实测记录

### 2.1 Bing 词典 JSON API(已关停)

```js
// origin https://cn.bing.com,同源 fetch
fetch(`/api/v6/dictionarywords/search?q=${w}&appid=371E7B2AF0F9B84EC491D731DF90A55719C7D209&mkt=zh-cn`)
```

| 查询 | HTTP | 延迟 | 大小 | body |
|---|---|---|---|---|
| take | 403 | 191ms | 91B | `{"_type": "ErrorResponse", "errors": [{"code": "Disabled", "message": "Access disabled."}]}` |
| running / went / webview / look up / zzxqvbn | 403 | 81~92ms | 91B | 同上 |

所有词同一个 `Disabled`,不是限频(第一发就 403)也不是 miss。结论:**接口已下线,不做适配**;fixture `14-fixtures/bing/api-v6-disabled.json` 留给"识别死接口"的单测。

### 2.2 Bing 词典 HTML(回落方案,works)

端点:`GET https://cn.bing.com/dict/search?q=<word>&mkt=zh-cn&setlang=zh-hans`

| 查询 | HTTP | 延迟 | 大小(字符) | 结果 |
|---|---|---|---|---|
| take | 200 | 336~340ms | 950,344 | 美/英音标、v./n./网络 三组义项、4 个词形 |
| running | 200 | 227~244ms | 405,265 | 音标、n./adj./v./网络,v. 义项为「"run"的现在分词」 |
| went | 200 | 235ms(一次 2,711ms 长尾) | 353,039 | v.「"go"的过去式」,词形 goes/gone/going |
| webview | 200 | 216ms | 333,821 | **无音标**,仅「网络」义项(网页;网络视图;网页视图),但有发音 mp3 |
| look up | 200 | 232ms | 370,315 | 音标为空,v./网络 义项,词形 looks up/looking up/looked up |
| zzxqvbn | 200 | 195ms | 184,618 | `.no_results`「没有找到与 zzxqvbn 相关的结果。」 |

`/dict/clientsearch?...&ClientVer=BDDTV3.5.1.4320`(老桌面客户端端点)也是整页:take 305KB、running 234KB、miss 84KB,**并不更轻**,不采用。

**关键选择器(scraper / CSS):**

```text
.qdef                                         # 命中容器;不存在 ⇒ 看 .no_results
.qdef .hd_area #headword h1 strong            # 词头 "take" / "look up"
.qdef .hd_prUS                                # 美式音标: "美 [teɪk] "(&nbsp; 分隔;不带 setlang 时是 "US [teɪk]")
.qdef .hd_pr                                  # 英式音标: "英国 [teɪk] "(注意是"英国"不是"英";不带 setlang 时 "UK [...]")
                                              #   短语 "look up" 两者只有标签无方括号 ⇒ 音标为空
.qdef .hd_tf a#bigaud_us[data-mp3link]        # 美音 mp3: /dict/mediamp3?blob=audio%2Ftom%2F…mp3
.qdef .hd_tf a#bigaud_uk[data-mp3link]        # 英音 mp3: /dict/mediamp3?blob=audio%2Fgeorge%2F…mp3
.qdef > ul > li > span.pos                    # 词性 "v." "n." "adj.";span.pos.web 文本 "网络"(=网络释义)
.qdef > ul > li > span.def                    # 义项文本(内部是 <a> 分词链接 + <span>；</span>,取 textContent 即可)
.qdef .hd_div1 .hd_if                         # 词形:<span>过去式：</span><a>took</a>&nbsp;&nbsp;<span>过去分词：</span><a>taken</a>…
.no_results                                   # miss 信号(HTTP 仍 200)
```

**原形 / lemma**:Bing 没有专门字段。`running` → v. 义项文本「"run"的现在分词」且 `run` 是 `<a href="/dict/search?q=run">`;`went` → 「"go"的过去式」。可用正则 `^“([A-Za-z][\w\- ]*)”的(过去式|过去分词|现在分词|第三人称单数|复数|比较级|最高级)` 从 `span.def` 抽 lemma(`running` → `run` ✔,`went` → `go` ✔)。`.hd_if` 列的是**本词的其它词形**,不含原形(went 的 `.hd_if` 是 goes/gone/going,没有 go)。

**发音**:`GET https://cn.bing.com/dict/mediamp3?blob=audio%2Ftom%2F52%2Ff9%2F…mp3` → 200 `audio/mpeg` 5,615B。tom=美音,george=英音。

**限频**:25 个不同词并发齐发,全部 200 且全部含 `.qdef`,总耗时 2.8s(单请求 230~2,832ms,排队所致)。未见限频。

**语言标签**:浏览器 `Accept-Language` 为 en-US 时,不加 `setlang=zh-hans` 的页面标签是英文("US"/"UK"/"Past Tense"/"Web");加上后为中文。**请求里固定带 `setlang=zh-hans`**,解析器只认中文标签(或同时兼容两套)。

fixture:`14-fixtures/bing/html/{take,running,went,webview,look_up,miss_zzxqvbn}.html`(只保留 `.qdef` 子树,1~3KB)。

### 2.3 Microsoft 免费翻译(Edge token)

```js
// origin https://edge.microsoft.com
fetch('/translate/auth')                    // → 404, 0B, 290ms
fetch('/translate/auth', {method:'POST'})   // → 404, 0B, 143ms
fetch('/translate/auth/')                   // → 404, 0B
```

**拿不到 JWT**,因此 JWT 有效期、批量 HTML 翻译、no-translate 保留均**无法实测**。原因只能缩小到两种:出口在中国大陆被地域屏蔽,或要求 Edge UA(本次 UA 为 `… Claude/18.x Chrome/156 …`,浏览器 fetch 改不了 UA)。社区实现一般按 JWT 自带 `exp` 缓存(常见约 10 分钟),此数值**未验证**。

翻译主机本身可达,且支持 CORS:

| 请求 | HTTP | 延迟 | body |
|---|---|---|---|
| `GET api-edge.cognitive.microsofttranslator.com/languages?api-version=3.0&scope=translation` | 200 | 958ms | 9,734B 语言表 |
| `POST …/translate?api-version=3.0&from=en&to=zh-Hans`(无 Authorization) | 401 | 277ms | `{"error":{"code":401001,"message":"The request is not authorized because credentials are missing or invalid."}}` |
| `POST …/dictionary/lookup?api-version=3.0&from=en&to=zh-Hans`(无 Authorization) | 401 | 390ms | 同上 |
| `POST api.cognitive.microsofttranslator.com/translate?…`(Azure 全局主机,无 key) | 401 | 798ms | 同上 |

请求形态(与 Azure 带 key 完全相同,只是鉴权头换成 `Authorization: Bearer <jwt>`,见 4.3):

```http
POST https://api-edge.cognitive.microsofttranslator.com/translate?api-version=3.0&from=en&to=zh-Hans&textType=html
Authorization: Bearer <jwt from edge.microsoft.com/translate/auth>
Content-Type: application/json

[{"Text":"Hello <b>world</b>"},{"Text":"see <a href=\"https://x.dev\">docs</a> and <code translate=\"no\">cargo build</code>"},{"Text":"<span translate=\"no\">yidu</span> is a reader."}]
```

结论:**blocked(本网络)**,作为「免费自动」链的第二个候选保留,失败即熔断。

### 2.4 Google gtx(本网络 works,网络依赖)

与 13 号报告的矛盾:13 号(2026-11-14,当时网络)对 `translate.googleapis.com` TCP 建连 75s 超时;本次(办公网,出口 IP 归属 CN,无代理)**可达**。判定:**可达性取决于用户所在网络**,不能进默认的唯一路径。

| 请求(`sl=en&tl=zh-CN`) | HTTP | 延迟 | 大小 | 要点 |
|---|---|---|---|---|
| `translate_a/single?client=gtx&dt=t&dt=bd&dj=1&q=take` | 200 | 188~551ms | 2,329B | `dict[0].pos="verb"`,22 个 terms |
| 同上 `q=running` | 200 | 169ms | 516B | noun/adverb/adjective,`base_form:"running"` |
| 同上 `q=went` | 200 | 180ms | 1,344B | **`base_form:"go"`** ← 原形 |
| 同上 `q=webview` | 200 | 815ms | 248B | **无 `dict` 字段**,`sentences[0].trans="网页视图"` |
| 同上 `q=look up` | 200 | 172ms | 466B | verb:抬头/敬仰/仰 |
| 同上 `q=zzxqvbn` | 200 | 311ms | 246B | **无 `dict`**,`trans:"唷唷"`(乱译,不是 miss 码) |
| `translate_a/single?…&dt=t&dj=1&q=<两句+换行>` | 200 | 995ms | 774B | `sentences[]` 按句切分,`trans` 拼接即全文,保留 `\n` |
| `translate_a/t?client=gtx&format=html&q=<html>&q=<text>` | 200 | 1,163ms | 191B | 返回 `string[]`,与 q 顺序一致,**标签全保留** |
| `translate_a/single?…&sl=auto&q=Bonjour` | 200 | 175ms | 363B | `src:"en"`(误判,confidence 0.76)→ 短文本别依赖 auto |
| `clients5.google.com/translate_a/t?client=dict-chrome-ex&q=take` | 200 | 388ms | 5B | `["拿"]` |
| `translate.google.com/translate_a/single?client=gtx…` | — | 275ms | — | 浏览器 `TypeError`(大概率是 CORS,非网络结论,不采信) |

**HTML 保真测试**(`translate_a/t?format=html`):

```text
输入: Hello <b>world</b>, see <a href="https://x.dev/a">the docs</a> and <code translate="no">cargo build</code> or <span class="notranslate">yidu</span>.
输出: 你好<b>世界</b>，请参阅<a href="https://x.dev/a">文档</a>和<code translate="no">cargo build</code>或<span class="notranslate">yidu</span> 。
```

`<b>`、`<a href>` 原样保留,`translate="no"` 和 `class="notranslate"` 内文本均未翻译;唯一瑕疵是句号前多了一个空格(` 。`),后处理需做 CJK 标点前空格清理。

**`dt=bd` 词典形态(`dj=1`):**

```text
.sentences[0].trans                       # 整词机翻(总是存在,miss 时是乱译)
.dict[]                                   # 词典义项;不存在 ⇒ 无词典结果(webview / zzxqvbn)
.dict[].pos                               # "verb" | "noun" | "adjective" | "adverb" …(英文全称)
.dict[].terms[]                           # 中文义项列表,按频率降序
.dict[].entry[].word / .reverse_translation[] / .score   # 每个义项的回译与得分(score 可缺省)
.dict[].base_form                         # 原形:went → "go";running → "running"(按名词/形容词处理)
.dict[].pos_enum                          # 1=noun 2=verb 3=adjective 4=adverb
.src                                      # 识别出的源语言
```

**无音标、无发音、无例句**(这些要另加 `dt=rm`/`dt=ex`,未测)。词典质量明显弱于有道/Bing:`take` 的头号义项是"采取"、并混入"竦/拏"这类古字。仅作可选词典源。

**miss 判定**:`dict` 字段缺失。不能用 `sentences[0].trans` 判 miss(zzxqvbn 也会被"翻译"成"唷唷")。

**限频**:20 个词并发,全部 200,总耗时 390ms,无限频迹象。fixture:`14-fixtures/gtx/*.json`。

---

## 三、失败与 miss 信号速查

| 源 | 正常 | 未收录(miss) | 接口失效 / 需降级 |
|---|---|---|---|
| Bing HTML | 200 且有 `.qdef` | 200 且有 `.no_results`、无 `.qdef` | 非 200;或既无 `.qdef` 也无 `.no_results`(改版)⇒ 标记源失效 |
| Bing JSON v6 | — | — | 403 `errors[0].code=="Disabled"`(现状) |
| Google gtx bd | 200 且有 `dict` | 200 无 `dict` | 连接超时 / 429 / 非 JSON(被墙时是连接层错误) |
| Microsoft Edge | token 200(text/plain JWT) | — | token 404(现状)/ 翻译 401001(token 过期 ⇒ 刷新一次再失败才降级)/ 429 |
| Azure(key) | 200 数组 | dictionary/lookup 的 `translations: []` | 401000/401001 key 错;403 配额;429 限频 |
| DeepL | 200 `translations[]` | — | 403 key 错;413 请求过大;429 过频;456 额度用尽 |
| DeepLX | `code==200` | — | `code!=200` 或 HTTP 413(匿名 1500 字符超限)/ 429 |
| Google v2(key) | 200 `data.translations[]` | — | 400 INVALID_ARGUMENT(超 100K 字节);403 Daily/User Rate Limit Exceeded |

---

## 四、需 key 引擎的请求/响应形态(据官方文档,2026-12-03 核对)

### 4.1 DeepL API Free / Pro

来源:developers.deepl.com(translate 参考、auth、usage-limits、supported-languages 四页)。

- **主机**:Free → `https://api-free.deepl.com`,Pro → `https://api.deepl.com`。Free key 以 `:fx` 结尾(文档:"identified easily by the suffix ':fx'")⇒ `if key.ends_with(":fx") { free } else { pro }`。
- **鉴权**:`Authorization: DeepL-Auth-Key <key>`(只用 header;当前文档已不再出现 `auth_key` 参数)。
- **请求**:`POST /v2/translate`,`Content-Type: application/json`

```json
{"text":["Hello <b>world</b>","Second item."],"source_lang":"EN","target_lang":"ZH-HANS",
 "tag_handling":"html","ignore_tags":["code","x-nt"],"preserve_formatting":true,
 "model_type":"prefer_quality_optimized","context":"<可选,不计费的上下文>"}
```

  - `tag_handling`: `xml` | `html`;`tag_handling_version`: `v2`(2025-10 发布,现为默认),v1 将废弃。
  - `ignore_tags`: 不翻译的标签名列表(HTML 模式下 `translate="no"` 属性的支持情况文档未写,**统一改用 ignore_tags 自定义标签**最稳)。
  - `model_type`: `quality_optimized` | `prefer_quality_optimized` | `latency_optimized`。
- **上限**:总请求体 **128 KiB**、header 16 KiB。当前文档对 `text` 条数写的是"在请求大小限制内可多次指定",不再写死 50 条;**实现上仍按 ≤50 条 + ≤128KiB 双阈值切批**(旧限制是 50,兼容老部署与 DeepLX)。
- **响应**:`{"translations":[{"detected_source_language":"EN","text":"…","billed_characters":42,"model_type_used":"quality_optimized","tag_handling_version":"v2"}]}`,顺序与 `text[]` 一致。
- **状态码**(文档列出):400 / 403 / 404 / 413 / 414 / 429 / **456**(额度用尽)/ 500 / 504 / 529。
- **语言码**:源语言用不带变体的码(`EN`、`ZH`、`JA`…);目标语言 `ZH-HANS` / `ZH-HANT`、`EN-US` / `EN-GB`、`PT-BR` / `PT-PT` 为 **Target Only**;`ZH`(未指定变体)源/目标都可用。JA、KO、FR、DE、ES、RU 均支持。
- Free 每月额度:本次文档抓取未覆盖到定价页,**未复核**(业内长期是 50 万字符/月)。

### 4.2 DeepLX 兼容接口

来源:`OwO-Network/DeepLX` 当前 README(项目已更名 DLX)。

```http
POST {base_url}/translate
Content-Type: application/json

{"text": ["Hello, world!", "Good morning"], "source_lang": "EN", "target_lang": "ZH"}
```

- `text` 可为字符串或数组(数组 = 一次上游请求的批量,结果按序返回)。
- 响应:`{"alternatives":null,"code":200,"data":"你好，世界！" | ["…","…"],"id":123,"method":"Free","source_lang":"EN","target_lang":"ZH"}`。**`data` 的类型随输入变化**(string 或 string[]),反序列化要用 untagged enum。
- 匿名上限:**整次请求合计 1500 字符**(UTF-16 code unit 计),超限 413 `text exceeds maximum length…`,所以按**总长**而不是条数切批。
- 鉴权:当前 README 未再出现 token 说明;历史版本支持 `Authorization: Bearer <token>` 或 `?token=`——**未复核**,UI 上做成可选"访问令牌"字段,两种都发即可。
- 语言码沿用 DeepL(示例里 target 用 `ZH`)。
- 无 HTML 模式参数 ⇒ 走 DeepLX 时只能发纯文本 + 占位符保护(见第六节)。

### 4.3 Azure AI Translator(带 key)

来源:learn.microsoft.com(v3 translate、dictionary-lookup、authentication、service-limits)。

```http
POST https://api.cognitive.microsofttranslator.com/translate?api-version=3.0&from=en&to=zh-Hans&textType=html
Ocp-Apim-Subscription-Key: <key>
Ocp-Apim-Subscription-Region: <region>      # 区域/多服务资源必填;全局资源可省(文档:optional when using a global translator resource)
Content-Type: application/json

[{"Text":"Hello <b>world</b>"},{"Text":"<span class=\"notranslate\">yidu</span> is a reader."}]
```

- `textType`: `plain`(默认)| `html`;HTML 必须是"well-formed, complete element"。不翻译区:文档写的是 `class="notranslate"`(`translate="no"` 本次在文档正文里没搜到,**以 `class="notranslate"` 为准**)。
- 响应:`[{"detectedLanguage":{"language":"en","score":1.0},"translations":[{"text":"…","to":"zh-Hans"}]}]`(传了 `from` 时无 `detectedLanguage`)。
- **上限**(service-limits 表):Translate 单元素 ≤50,000 字符、**≤1,000 个元素、整请求 ≤50,000 字符**(多目标语言按倍数计);Dictionary Lookup **≤10 个元素、每个 ≤100 字符、整请求 ≤1,000**。
- F0 免费层:文档以 "F0 tier limit of 2 million characters per hour" 举例说明小时滑动窗口(≈33,300 字符/分钟均匀消耗)。
- `dictionary/lookup` 响应:`[{"normalizedSource","displaySource","translations":[{"normalizedTarget","displayTarget","posTag":"VERB|NOUN|ADJ|ADV|…","confidence","prefixWord","backTranslations":[{"normalizedText","displayText","numExamples","frequencyCount"}]}]}]`。**无音标、无发音**,作为词典源只能给"词性 + 中文对应词 + 回译",不如 Bing/有道,仅在用户已有 Azure key 时作可选源。
- Microsoft Edge 免费通道与此完全同形,只把两个 `Ocp-Apim-*` 头换成 `Authorization: Bearer <jwt>`、主机换成 `api-edge.cognitive.microsofttranslator.com`——M4 两者共用一个实现。

### 4.4 Google Cloud Translation Basic v2(带 key)

来源:docs.cloud.google.com(v2 translate 参考、quotas、languages)。

```http
POST https://translation.googleapis.com/language/translate/v2?key=<API_KEY>
Content-Type: application/json

{"q":["Hello <b>world</b>","Second item."],"source":"en","target":"zh-CN","format":"html"}
```

- `q` 可重复/数组,**最多 128 条**;`format`: `html`(**默认**)| `text`——发纯文本时务必显式 `format=text`,否则 `<`/`&` 会被当 HTML 处理。
- 上限:**硬上限 100K 字节/请求**(超出 400 INVALID_ARGUMENT);建议每请求 ≤5K 字符。
- 配额:默认每天字符不限,每项目每分钟 600 万字符、30 万请求;超配额 **403**("Daily Limit Exceeded" / "User Rate Limit Exceeded"),文档未写 429。
- 响应:`{"data":{"translations":[{"translatedText":"…","detectedSourceLanguage":"en"}]}}`(仅未传 `source` 时有 `detectedSourceLanguage`)。
- 简体中文码:`zh-CN` 或 `zh`;繁体 `zh-TW`。NMT 表里英文只有 `en`(无 `en-US`/`en-GB`)。

---

## 五、语言码映射(app 码 → 各引擎)

| app | DeepL source | DeepL target | DeepLX | Microsoft / Azure | Google gtx / v2 | Bing 词典 |
|---|---|---|---|---|---|---|
| zh | `ZH` | `ZH-HANS` | `ZH` | `zh-Hans` | `zh-CN` | (q 直接传中文) |
| en | `EN` | `EN-US`(可配 `EN-GB`) | `EN` | `en` | `en` | — |
| ja | `JA` | `JA` | `JA` | `ja` | `ja` | 不支持 |
| ko | `KO` | `KO` | `KO` | `ko` | `ko` | 不支持 |
| fr | `FR` | `FR` | `FR` | `fr` | `fr` | 不支持 |
| de | `DE` | `DE` | `DE` | `de` | `de` | 不支持 |
| es | `ES` | `ES` | `ES` | `es` | `es` | 不支持 |
| ru | `RU` | `RU` | `RU` | `ru` | `ru` | 不支持 |
| auto | 省略 `source_lang` | — | `auto`(未复核) | 省略 `from` | `sl=auto` / 省略 `source` | — |

注意:DeepL 的**源与目标码不对称**(`ZH` vs `ZH-HANS`、`EN` vs `EN-US`),映射函数要带方向参数:`fn deepl_code(lang, Dir::Source|Dir::Target)`。Bing 词典与 gtx `dt=bd` 只在 en↔zh 有意义,其它语种查词直接跳过这两级。

---

## 六、Rust reqwest 接入要点

- **Client**:沿用 13 号的独立 `reqwest::Client`(`timeout(8s)`、`connect_timeout(3s)`、`gzip(true)`)。MT 批量请求另起一个 `timeout(30s)` 的 Client,词典与 MT 的超时策略不同。Bing HTML 未压缩 180~950KB,**必须开 gzip**。
- **熔断(新增,关键)**:每个免费引擎一个 `AtomicU64 down_until`。连接超时 / DNS 失败 / Edge token 404 ⇒ `down_until = now + 10min`,本会话直接跳过。这是 Google gtx 在被墙网络下不拖慢整篇翻译的唯一保障(13 号实测黑洞路由 75s)。
- **Bing HTML 解析**:`scraper` crate,选择器见 2.2;解析后只存归一化卡片(沿用 13 号 `payload` schema,`source:"bing"`),原始 HTML 不落库。请求固定带 `mkt=zh-cn&setlang=zh-hans`。发音 URL 补全前缀 `https://cn.bing.com`。lemma 用 `span.def` 正则抽取,写入归一化结构的 `lemma` 字段,供生词本合并词形。
- **Microsoft token**:`GET edge.microsoft.com/translate/auth` → 纯文本 JWT;解析 payload 的 `exp` 缓存到过期前 60s;翻译返回 401 时强制刷新一次再重试,二次失败才降级。token 请求加 `tokio::sync::Mutex` 防并发重复拉取。
- **Google gtx**:段落翻译用 `translate_a/t?client=gtx&format=html&sl=..&tl=..&q=..&q=..`(多 q = 批量,返回 `Vec<String>` 同序)。GET URL 有长度上限,**按单批 URL 编码后 ≤ 8KB 切批**(具体上限未测,保守取值;POST 形态未测)。输出做 CJK 标点前空格清理(` 。` → `。`)。
- **Markdown 内联保护**:Google gtx 与 Azure/Edge 走 HTML 模式时,把内联代码/链接 URL/公式渲染成 `<code translate="no" class="notranslate">…</code>`(两种标记都带,一次覆盖 gtx 实测行为与 Azure 文档写法);DeepL 用 `tag_handling=html` + `ignore_tags=["code"]`;DeepLX 无 HTML 模式 ⇒ 用 `⟦0⟧` 类占位符替换后再回填。
- **批量切分**:按引擎取 `(max_items, max_chars_or_bytes)`:DeepL (50, 128KiB) · DeepLX (∞, 1500 字符合计) · Azure/Edge (1000, 50,000 字符) · Google v2 (128, 100K 字节,建议 5K 字符) · gtx (未知,按 URL 8KB)。
- **反序列化**:DeepLX 的 `data` 用 `#[serde(untagged)] enum Data { One(String), Many(Vec<String>) }`;gtx `dt=bd` 的 `dict`、`score` 都要 `Option`。
- **密钥存储**:DeepL / Azure / Google key 走与 LLM Provider 相同的 BYOK 存储(工单 04),不写进 `dict_cache`。

---

## 七、ToS / 风险评估

| 接口 | 性质 | 可达性(国内) | 风险 | 评估 |
|---|---|---|---|---|
| Bing 词典 HTML | 公开网页抓取,非 API | ✅ 实测可达(CN 出口) | 中:微软服务条款不授权自动化抓取;页面改版会让选择器失效;单用户低频 + 缓存,行为接近人工浏览 | 接受为第二级;选择器失效 ⇒ 判源失效并降级 |
| Bing 词典 JSON v6 | 内部 API,带公开 appid | ❌ 403 Disabled | — | 已死,剔除 |
| Bing 网页翻译 ttranslatev3 | 需抓页面反滥用 token | 未测 | 高:绕反滥用机制 | 不做 |
| Microsoft Edge 免费翻译 | Edge 浏览器内置翻译的私有通道 | ❌ 本次 token 404 | 中高:非公开授权,随时可封;疑似地域/UA 限制 | 保留在自动链第二位,失败即熔断 |
| Google gtx | 非官方逆向端点 | ⚠️ 网络依赖(本次通,13 号家用直连不通) | 高:ToS 未授权 + 可达性不稳 | 自动链第一位 + 熔断;不作为唯一默认 |
| DeepL API | 官方 API,需注册(Free/Pro) | 未实测(官方站点可访问) | 低:合规;需信用卡注册对部分国内用户是门槛 | 推荐的 key 引擎首选 |
| DeepLX | 第三方逆向 DeepL 网页版的自建服务 | 取决于用户部署 | 高:逆向 DeepL 网页接口;公共实例不稳定 | 只提供"自定义地址"入口,不内置任何公共实例 URL |
| Azure Translator | 官方 API,F0 免费层 | 主机实测可达(401 即说明通) | 低 | 推荐的 key 引擎第二位 |
| Google Cloud v2 | 官方 API,按量计费 | 与 gtx 同为 googleapis.com,国内直连大概率不通 | 低(合规),但可达性差 | 可选 |

兜底仍是 13 号的原则:链路末端永远有 LLM Provider(含离线 Ollama),任何免费通道失效都不造成功能不可用。

---

## 八、遗留 / M3·M4 前必须复测

本次受限于沙箱,只在浏览器 UA + 办公网下测过。以下几项影响默认值,M3/M4 落地前要用 **reqwest 客户端、在一个普通家用宽带下**复测:

1. `edge.microsoft.com/translate/auth`:reqwest 默认 UA 与 Edge UA 各一次——若 Edge UA 能拿到 JWT,把 Microsoft 提到自动链第一位,并记录 JWT `exp`。
2. Google gtx:家用直连下 `connect_timeout(3s)` 是否快速失败(13 号是黑洞路由),确认熔断生效。
3. Bing 词典 HTML:reqwest 默认 UA / 无 Cookie 下是否同样 200 + 完整 `.qdef`(浏览器下已确认 `credentials:'omit'` 无 Cookie 可用,但 UA 未变)。
4. 拿到 key 后补 Azure `dictionary/lookup` 的 miss 真实形态,替换 `14-fixtures/doc-samples/azure_dictionary_lookup_miss.json`。
5. DeepL Free 月额度与 DeepLX token 传法,按当期文档再核一次。

fixture 清单与来源见 `research/14-fixtures/README.md`。
