// 查词来源的显示名 + 发音地址(查词卡 / 生词本 / 复习共用,避免各处各写一套导致标签对不上)

/** DictCard.source 与 vocab_entries.source 共用同一套取值 */
export const SOURCE_LABEL: Record<string, string> = {
  youdao: "有道词典",
  bing: "必应词典",
  dictapi: "Free Dictionary",
  microsoft: "微软翻译",
  google: "Google 翻译",
  deepl: "DeepL",
  mt: "机器翻译",
  model: "模型",
  manual: "手动",
  miss: "未收录",
  dict: "词典", // 旧版本写入的取值
};

/** 查词来源(与 Rust dict::ALL_SOURCES 对应);查词卡上可逐个切换 */
export const CARD_SOURCES = ["youdao", "bing", "dictapi", "mt", "model"];
export const DEFAULT_DICT_SOURCES = "youdao,bing,dictapi,mt,model";

/** 设置页上的来源说明 */
export const SOURCE_DESC: Record<string, string> = {
  youdao: "英汉双语释义、音标、例句(免费)",
  bing: "必应英汉词典,国内直连(免费)",
  dictapi: "英文释义(英英),非中文母语时也可用(免费)",
  mt: "机器翻译:用已配置的翻译引擎,没有就用免密钥的微软翻译",
  model: "大模型兜底:前面都查不到时让当前模型出释义(消耗 token)",
};

/** 机器翻译引擎类服务商(与 Rust mt::KINDS 对应);其余是大模型 */
export const MT_KINDS = ["microsoft", "google", "deepl"];
export const isMt = (kind: string) => MT_KINDS.includes(kind);

/** 生词本列表里的短标签 */
export function sourceShort(source: string): string {
  return SOURCE_LABEL[source] ?? source;
}

/** 有道真人发音(英音 type=1,美音 type=2;type=0 为默认) */
export function audioUrl(word: string, type: 0 | 1 | 2 = 0): string {
  return `https://dict.youdao.com/dictvoice?type=${type}&audio=${encodeURIComponent(word)}`;
}

export function speak(word: string, url?: string) {
  new Audio(url || audioUrl(word)).play().catch(() => {});
}
