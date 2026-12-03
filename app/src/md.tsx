// 共享 markdown 渲染(react-markdown + remark-gfm)+ 点词交互(工单 01:组件树注入)
// + 术语译后高亮(工单 06 可视化:命中词下划线标记,点击弹卡)
import React, { useMemo, useState } from "react";
import Markdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { sanitizeHtml } from "./blocks";
import type { BlockKind } from "./types";

/** ctx.sentence:点击处所在的那一句(块内按句切分);ctx.surface:原文里的词形(未小写) */
export type WordCtx = { surface: string; sentence?: string };
export type WordHandler = (w: string, x: number, y: number, ctx?: WordCtx) => void;
export type TermHit = { from: string; to: string };
export type TermHandler = (t: TermHit, x: number, y: number) => void;

// 英文词:字母开头,允许内部撇号(don't)与连字符(well-known)
const WORD_RE = /[A-Za-z]+(?:['’][A-Za-z]+)*(?:-[A-Za-z]+)*/;
// 's 是缩写而非所有格的代词(it's = it is),保留整体
const S_CONTRACTION = new Set(["it", "that", "what", "there", "here", "he", "she", "who", "let", "where", "how"]);

/** 从点击的 token 里取出可查的词:去标点、统一撇号、去所有格 's、小写;取不到返回 null */
export function wordOf(tok: string): string | null {
  const m = tok.match(WORD_RE);
  if (!m) return null;
  let w = m[0].replace(/’/g, "'");
  const poss = w.match(/^(.+)'s$/i);
  if (poss && !S_CONTRACTION.has(poss[1].toLowerCase())) w = poss[1];
  w = w.replace(/'$/, "").toLowerCase();
  return w.length > 1 ? w : null;
}

const BLOCK_SEL = "p,li,td,th,h1,h2,h3,h4,h5,h6,blockquote";

/** 点击处所在的句子:块文本按 Intl.Segmenter 切句,取包含该 token 偏移的那一句(≤300 字) */
function sentenceAt(el: HTMLElement): string | undefined {
  const block = el.closest(BLOCK_SEL);
  if (!block) return undefined;
  const full = block.textContent ?? "";
  let offset = 0;
  try {
    const r = document.createRange();
    r.setStart(block, 0);
    r.setEnd(el, 0);
    offset = r.toString().length;
  } catch { /* 取不到偏移就按块首 */ }
  let sentence = full;
  const Seg = (Intl as unknown as { Segmenter?: new (l: string, o: { granularity: string }) => { segment: (s: string) => Iterable<{ segment: string; index: number }> } }).Segmenter;
  if (Seg) {
    for (const s of new Seg("en", { granularity: "sentence" }).segment(full)) {
      if (offset >= s.index && offset < s.index + s.segment.length) { sentence = s.segment; break; }
    }
  }
  sentence = sentence.replace(/\s+/g, " ").trim();
  return sentence ? sentence.slice(0, 300) : undefined;
}

// 纯文本切词:英文词加 span.w 可点(沿用原型交互)。链接内:普通点击照常打开,⌥/Alt+点击查词
function WordText({ text, onWord }: { text: string; onWord?: WordHandler }) {
  const parts = useMemo(
    () =>
      text.split(/(\s+)/).map((tok, i) =>
        /^\s+$/.test(tok) || !tok ? (
          <span key={i}>{tok}</span>
        ) : (
          <span
            key={i}
            className="w"
            onClick={(e) => {
              if (!onWord) return;
              const sel = window.getSelection();
              if (sel && sel.toString()) return; // 拖选文本时不弹查词卡
              const el = e.currentTarget as HTMLElement;
              if (el.closest("a") && !e.altKey) return; // 链接:让点击照常生效
              const w = wordOf(tok);
              if (!w) return;
              e.stopPropagation();
              e.preventDefault();
              const surface = (tok.match(WORD_RE)?.[0] ?? w).replace(/’/g, "'");
              onWord(w, e.clientX, e.clientY, { surface, sentence: sentenceAt(el) });
            }}
          >
            {tok}
          </span>
        ),
      ),
    [text, onWord],
  );
  return <>{parts}</>;
}

// 术语高亮:按命中术语的 target 词切文本,命中片段包 span.tm
function TermText({ text, hits, onTerm }: { text: string; hits: TermHit[]; onTerm?: TermHandler }) {
  const parts = useMemo(() => {
    const targets = [...new Set(hits.map((h) => h.to))].filter(Boolean);
    if (!targets.length) return [text];
    const re = new RegExp(`(${targets.map((t) => t.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")).join("|")})`, "g");
    return text.split(re);
  }, [text, hits]);
  if (!onTerm || parts.length <= 1) return <>{text}</>;
  return (
    <>
      {parts.map((seg, i) => {
        const hit = hits.find((h) => h.to === seg);
        if (!hit) return <span key={i}>{seg}</span>;
        return (
          <span key={i} className="tm" onClick={(e) => {
            const sel = window.getSelection();
            if (sel && sel.toString()) return; // 拖选文本时不弹术语卡
            e.stopPropagation();
            onTerm(hit, e.clientX, e.clientY);
          }}>
            {seg}
          </span>
        );
      })}
    </>
  );
}

// 把 p/li/td 等文本节点替换为可点词版本;有术语命中时叠加术语高亮
function clickableComponents(onWord?: WordHandler, termHits?: TermHit[], onTerm?: TermHandler) {
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const wrap = (tag: string) => function Clickable(props: any) {
    const { children, node: _node, ...rest } = props;
    const mapped = React.Children.map(children, (c: React.ReactNode, i: number) => {
      if (typeof c !== "string") return c;
      if (termHits?.length && onTerm) return <TermText key={i} text={c} hits={termHits} onTerm={onTerm} />;
      return <WordText key={i} text={c} onWord={onWord} />;
    });
    return React.createElement(tag, rest as never, ...(mapped ?? []));
  };
  return {
    p: wrap("p"),
    li: wrap("li"),
    td: wrap("td"),
    th: wrap("th"),
    // 行内强调 / 链接 / 标题里的词也可点(此前只包 p/li/td/th 的直接文本子节点)
    strong: wrap("strong"),
    em: wrap("em"),
    del: wrap("del"),
    a: wrap("a"),
    h1: wrap("h1"),
    h2: wrap("h2"),
    h3: wrap("h3"),
    h4: wrap("h4"),
    h5: wrap("h5"),
    h6: wrap("h6"),
    table: TableWrap,
  };
}

// 表格外包一层:窄宽横向滚动(§2.2.8)
// eslint-disable-next-line @typescript-eslint/no-explicit-any
function TableWrap(props: any) {
  const { node: _node, ...rest } = props;
  return <div className="tbl"><table {...rest} /></div>;
}

/** 直通块(不译):代码 / HTML(白名单清洗后按 html 渲染)/ 分隔线 / 脚注与链接定义 */
export function PassBlock({ kind, src }: { kind: BlockKind; src: string }) {
  if (kind === "code") return <CodeBox src={src} />;
  if (kind === "html") return <div className="md html-block selectable" dangerouslySetInnerHTML={{ __html: sanitizeHtml(src) }} />;
  if (kind === "hr") return <hr className="md-hr" />;
  return <div className="selectable font-code text-[12px] leading-relaxed text-t3 whitespace-pre-wrap break-all">{src}</div>;
}

// 代码块展示:src 是 markdown 原文(含围栏),剥出正文与语言;右上复制按钮
export function CodeBox({ src }: { src: string }) {
  const [copied, setCopied] = useState(false);
  const lines = src.split("\n");
  const first = lines[0] ?? "";
  const fenced = first.startsWith("```") || first.startsWith("~~~");
  const lang = fenced ? first.replace(/^[`~]+/, "").trim() || "code" : "text";
  const body = fenced
    ? lines.slice(1, lines.at(-1)?.trim().startsWith("```") || lines.at(-1)?.trim().startsWith("~~~") ? -1 : undefined).join("\n")
    : src;
  const copy = async () => {
    try { await navigator.clipboard.writeText(body); setCopied(true); window.setTimeout(() => setCopied(false), 1200); } catch {}
  };
  return (
    <div className="selectable overflow-hidden rounded-lg bg-codebg px-3.5 py-3">
      <div className="mb-2 flex items-center justify-between gap-2">
        <span className="text-[11px] text-codedim">代码块 · 不翻译</span>
        <span className="flex items-center gap-2">
          <span className="font-code text-[11px] text-codedim">{lang}</span>
          <button className="btn !h-[20px] !px-2 !text-[11px]" onClick={copy}>
            {copied ? "✓ 已复制" : "复制"}
          </button>
        </span>
      </div>
      <pre className="overflow-x-auto font-code text-[12px] leading-relaxed text-codetx">{body}</pre>
    </div>
  );
}

// 通用 markdown 块渲染:onWord 存在时原文可点词;termHits+onTerm 存在时译文术语高亮
export function Md({ text, onWord, termHits, onTerm, defs }: { text: string; onWord?: WordHandler; termHits?: TermHit[]; onTerm?: TermHandler; defs?: string }) {
  // defs:文内引用式链接定义,附在末尾供解析(定义本身不渲染任何内容)
  const src = defs ? `${text}\n\n${defs}` : text;
  return <Markdown remarkPlugins={[remarkGfm]} components={clickableComponents(onWord, termHits, onTerm) as never}>{src}</Markdown>;
}
