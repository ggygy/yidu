// 富文本粘贴 → Markdown(「格式:Markdown」时用):从网页 / Google Docs / Word 复制的 text/html 里
// 还原标题、列表、表格、链接、加粗、代码块。只在 HTML 里真有结构时接管,否则返回 null 用纯文本
// (再由 Rust 侧 mdguess 猜结构)。编辑器(VS Code 等)复制的只有 div/span 着色,不接管。

const BLOCK = new Set([
  "p", "div", "section", "article", "header", "footer", "main", "aside", "nav", "figure", "figcaption",
  "h1", "h2", "h3", "h4", "h5", "h6", "ul", "ol", "li", "table", "pre", "blockquote", "hr", "dl", "dt", "dd", "details", "summary", "address",
]);
const BLOCK_SEL = [...BLOCK].join(",");
const DROP = new Set(["script", "style", "meta", "link", "noscript", "template", "head", "title", "svg", "button", "input", "select", "textarea", "iframe"]);
const STRUCTURE = "h1,h2,h3,h4,h5,h6,table,ul,ol,pre,blockquote,a[href]";

/** 粘贴的 HTML 转 Markdown;没有可用结构时返回 null */
export function htmlToMarkdown(html: string): string | null {
  if (!html || !/<[a-z]/i.test(html)) return null;
  const doc = new DOMParser().parseFromString(html, "text/html");
  const body = doc.body;
  if (!body || !body.querySelector(STRUCTURE)) return null;
  const out = blocks(body).join("\n\n");
  const md = out.replace(/\n{3,}/g, "\n\n").replace(/[ \t]+\n/g, "\n").trim();
  return md || null;
}

function tagOf(n: Node): string {
  return n.nodeType === 1 ? (n as Element).tagName.toLowerCase() : "";
}

function styleOf(el: Element): CSSStyleDeclaration | null {
  return (el as HTMLElement).style ?? null;
}

/** 行内:加粗 / 斜体 / 代码 / 链接 / 图片 / 换行 */
function inline(n: Node, ctx: { cell?: boolean } = {}): string {
  if (n.nodeType === 3) return (n.textContent ?? "").replace(/[\s ]+/g, " ");
  if (n.nodeType !== 1) return "";
  const el = n as Element;
  const tag = tagOf(el);
  if (DROP.has(tag)) return "";
  const kids = () => Array.from(el.childNodes).map((c) => inline(c, ctx)).join("");
  const wrap = (mark: string, s: string) => {
    // 空白挪到标记外面:「** 加粗**」不是合法强调
    const m = s.match(/^(\s*)([\s\S]*?)(\s*)$/)!;
    return m[2] ? `${m[1]}${mark}${m[2]}${mark}${m[3]}` : s;
  };
  const st = styleOf(el);
  const boldStyle = !!st && (st.fontWeight === "bold" || Number(st.fontWeight) >= 600);
  const italicStyle = !!st && st.fontStyle === "italic";
  switch (tag) {
    case "br":
      return ctx.cell ? " " : "\\\n";
    case "b":
    case "strong":
      // Google Docs 用 <b style="font-weight:normal"> 包住整篇
      return st && (st.fontWeight === "normal" || st.fontWeight === "400") ? kids() : wrap("**", kids());
    case "i":
    case "em":
      return wrap("*", kids());
    case "del":
    case "s":
    case "strike":
      return wrap("~~", kids());
    case "code":
    case "kbd":
    case "samp": {
      const t = el.textContent ?? "";
      if (!t.trim()) return t;
      const fence = t.includes("`") ? "``" : "`";
      return `${fence}${t.replace(/\s+/g, " ")}${fence}`;
    }
    case "a": {
      const href = el.getAttribute("href") ?? "";
      const text = kids();
      if (!href || /^(javascript:|#)/i.test(href) || !text.trim()) return text;
      if (text.trim() === href) return `<${href}>`;
      return `[${text.trim()}](${href.replace(/\s/g, "%20").replace(/\)/g, "%29")})`;
    }
    case "img": {
      const src = el.getAttribute("src") ?? "";
      return /^https?:/i.test(src) ? `![${(el.getAttribute("alt") ?? "").replace(/[[\]]/g, "")}](${src})` : "";
    }
    default: {
      let s = kids();
      if (boldStyle) s = wrap("**", s);
      if (italicStyle) s = wrap("*", s);
      return s;
    }
  }
}

/** 块级:把一个容器的子节点切成若干 Markdown 块 */
function blocks(el: Element): string[] {
  const out: string[] = [];
  let buf = "";
  const flush = () => {
    const t = buf.split("\n").map((l) => l.trim()).join("\n").trim();
    if (t && t !== "\\") out.push(t.replace(/\\$/, ""));
    buf = "";
  };
  for (const n of Array.from(el.childNodes)) {
    const tag = tagOf(n);
    if (tag && DROP.has(tag)) continue;
    if (tag && BLOCK.has(tag)) {
      flush();
      out.push(...block(n as Element));
    } else if (tag && (n as Element).querySelector(BLOCK_SEL)) {
      // 行内标签包着块级内容(Google Docs 整篇包在 <b style="font-weight:normal"> 里):当容器展开
      flush();
      out.push(...blocks(n as Element));
    } else {
      buf += inline(n);
    }
  }
  flush();
  return out;
}

function block(el: Element): string[] {
  const tag = tagOf(el);
  switch (tag) {
    case "h1": case "h2": case "h3": case "h4": case "h5": case "h6": {
      const t = inline(el).replace(/\\\n/g, " ").replace(/\s+/g, " ").trim()
        .replace(/^\*\*(.*)\*\*$/, "$1"); // 标题里整行加粗是样式,去掉
      return t ? [`${"#".repeat(Number(tag[1]))} ${t}`] : [];
    }
    case "ul":
    case "ol":
      return [list(el, 0).join("\n")].filter(Boolean);
    case "table":
      return table(el);
    case "pre": {
      const code = el.querySelector("code");
      const lang = ((code ?? el).className.match(/(?:language|lang)-([\w+-]+)/) ?? [])[1] ?? "";
      const text = (el.textContent ?? "").replace(/\n$/, "");
      const fence = text.includes("```") ? "~~~" : "```";
      return [`${fence}${lang}\n${text}\n${fence}`];
    }
    case "blockquote":
      return [blocks(el).join("\n\n").split("\n").map((l) => (l ? `> ${l}` : ">")).join("\n")].filter((s) => s !== ">");
    case "hr":
      return ["---"];
    case "dt":
      return [`**${inline(el).trim()}**`];
    case "li": // 散落在列表外的 li
      return [list(el.parentElement ?? el, 0, [el]).join("\n")];
    default:
      return blocks(el);
  }
}

function list(el: Element, depth: number, only?: Element[]): string[] {
  const ordered = tagOf(el) === "ol";
  let n = Number(el.getAttribute("start") ?? "1") || 1;
  const lines: string[] = [];
  const items = only ?? Array.from(el.children).filter((c) => tagOf(c) === "li");
  for (const li of items) {
    const marker = ordered ? `${n++}.` : "-";
    const pad = " ".repeat(marker.length + 1);
    const nested: string[] = [];
    const body: string[] = [];
    let buf = "";
    const flush = () => { const t = buf.replace(/\s+/g, " ").trim(); if (t) body.push(t); buf = ""; };
    for (const c of Array.from(li.childNodes)) {
      const t = tagOf(c);
      if (t === "ul" || t === "ol") { flush(); nested.push(...list(c as Element, depth + 1).map((l) => pad + l)); }
      else if (t && BLOCK.has(t)) { flush(); body.push(...block(c as Element)); }
      else buf += inline(c);
    }
    flush();
    const [first = "", ...rest] = body.join("\n").split("\n");
    lines.push(`${marker} ${first}`.trimEnd(), ...rest.map((l) => (l ? pad + l : "")), ...nested);
  }
  return lines;
}

function table(el: Element): string[] {
  const rows = Array.from(el.querySelectorAll("tr")).filter((tr) => tr.closest("table") === el);
  const cellsOf = (tr: Element) => Array.from(tr.children).filter((c) => /^t[dh]$/.test(tagOf(c)));
  // 排版用的表(嵌套表、单行 / 单列、格子里有块级内容):按普通内容展开
  const layout =
    !!el.querySelector("table") ||
    rows.length < 2 ||
    rows.every((r) => cellsOf(r).length < 2) ||
    rows.some((r) => cellsOf(r).some((c) => c.querySelector("p ~ p, ul, ol, h1, h2, h3, pre, div div")));
  if (layout) return rows.flatMap((r) => cellsOf(r).flatMap((c) => blocks(c)));
  const grid = rows.map((r) =>
    cellsOf(r).flatMap((c) => {
      const text = inline(c, { cell: true }).replace(/\s+/g, " ").trim().replace(/\|/g, "\\|");
      const span = Math.max(1, Number(c.getAttribute("colspan") ?? "1") || 1);
      return [text, ...Array(span - 1).fill("")];
    }),
  );
  const n = Math.max(...grid.map((r) => r.length));
  const line = (r: string[]) => `| ${[...r, ...Array(n - r.length).fill("")].join(" | ")} |`;
  const caption = el.querySelector("caption")?.textContent?.trim();
  return [
    ...(caption ? [`**${caption}**`] : []),
    [line(grid[0]), `|${Array(n).fill(" --- ").join("|")}|`, ...grid.slice(1).map(line)].join("\n"),
  ];
}

/** 在 textarea 光标处插入(保留撤销栈;不支持 execCommand 时退回 setRangeText 并补发 input 事件) */
export function insertAtCursor(el: HTMLTextAreaElement, text: string): void {
  el.focus();
  let ok = false;
  try { ok = document.execCommand("insertText", false, text); } catch { ok = false; }
  if (!ok) {
    el.setRangeText(text, el.selectionStart, el.selectionEnd, "end");
    el.dispatchEvent(new Event("input", { bubbles: true }));
  }
}
