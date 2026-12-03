// 查词卡(主窗点词 / 快捷窗划到单词 / 生词本展开):按设置的来源链查,命中本地缓存即时返回。
// 词形还原:running → run(卡头可切回原词形);来源条可单独切换某个来源重查。
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { Icon } from "./icons";
import * as api from "./api";
import { CARD_SOURCES, SOURCE_LABEL, speak } from "./dictsources";
import type { DictCard, VocabAdded } from "./types";

type Query = { word: string; source?: string; exact: boolean };

/** inline:不做浮层定位,铺在所在容器里(快捷窗划到单词、生词本展开时用) */
export function VocabCard({ word, surface, x = 0, y = 0, sentence, articleId, onClose, onAdded, inline, hideAdd }: {
  word: string;
  /** 原文里的词形(大小写 / 撇号原样);缺省同 word */
  surface?: string;
  x?: number;
  y?: number;
  sentence?: string;
  articleId?: number;
  onClose: () => void;
  onAdded?: (r: VocabAdded, lemma: string) => void;
  inline?: boolean;
  /** 生词本里展开时不需要「加入生词本」 */
  hideAdd?: boolean;
}) {
  const [q, setQ] = useState<Query>({ word, exact: false });
  const [card, setCard] = useState<DictCard | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const clicked = (surface ?? word).toLowerCase();

  // 换了要查的词(同一张浮层复用)才重置;首次挂载不重复查
  const lastWord = useRef(word);
  useEffect(() => {
    if (lastWord.current !== word) { lastWord.current = word; setQ({ word, exact: false }); }
  }, [word]);
  useEffect(() => {
    let live = true;
    setCard(null);
    setErr(null);
    api.lookupWord(q.word, q.source, q.exact).then((c) => { if (live) setCard(c); }).catch((e) => { if (live) setErr(String(e)); });
    return () => { live = false; };
  }, [q]);

  // 浮层定位:量实际高度,下方放不下就翻到点击处上方
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: x, top: y + 14 });
  useLayoutEffect(() => {
    if (inline || !ref.current) return;
    const h = ref.current.offsetHeight;
    const w = ref.current.offsetWidth;
    const below = y + 14;
    const top = below + h <= window.innerHeight - 8 ? below : Math.max(8, y - h - 10);
    setPos({ left: Math.max(8, Math.min(x, window.innerWidth - w - 8)), top });
  }, [inline, x, y, card, err]);

  const headword = card?.word || q.word;
  const shownSurface = card?.surface || "";

  const add = async () => {
    if (busy) return;
    const def = card?.senses.map((s) => `${s.pos ? s.pos + ". " : ""}${s.gloss}`).join("; ") || card?.web_trans.join(";") || card?.mt || "";
    setBusy(true);
    try {
      const r = await api.vocabAdd({
        word: headword,
        surface: clicked !== headword ? clicked : undefined,
        phonetic: card?.phonetic_us || card?.phonetic_uk || "",
        definition: def.slice(0, 500),
        source: !card || card.source === "miss" ? "manual" : card.source,
        sentence,
        article_id: articleId ?? null,
      });
      onAdded?.(r, headword);
      onClose();
    } catch (e) {
      setErr(String(e));
    } finally {
      setBusy(false);
    }
  };

  const phon = card?.phonetic_us || card?.phonetic_uk;
  return (
    <div
      ref={ref}
      className={inline
        ? "selectable w-full bg-surface rounded-xl shadow-[0_0_0_0.5px_var(--border)] p-3.5"
        : "selectable fixed w-[320px] max-h-[min(70vh,480px)] overflow-y-auto bg-surface rounded-xl shadow-[var(--shadow-card)] p-3.5 z-[60]"}
      style={inline ? undefined : { left: pos.left, top: pos.top }}
      onClick={(e) => e.stopPropagation()}
    >
      <div className="flex items-center gap-2 flex-wrap">
        {shownSurface && (
          <>
            <button className="border-none bg-transparent p-0 text-[13px] text-t3 hover:text-t1 underline decoration-dotted" title="按原词形查" onClick={() => setQ({ word: shownSurface, source: q.source, exact: true })}>{shownSurface}</button>
            <span className="text-t3 text-[12px]">→</span>
          </>
        )}
        <b className="text-[15px] font-semibold">{headword}</b>
        {phon && <span className="text-[11px] text-t3">/{phon}/</span>}
        <button title="发音" onClick={() => speak(headword, card?.audio)} className="tbtn ml-auto"><Icon n="volume" size={14} /></button>
      </div>
      {card?.lemma_hint && (
        <button className="mt-1 border-none bg-transparent p-0 text-[11px] text-accenttx hover:underline" onClick={() => setQ({ word: card.lemma_hint, source: q.source, exact: true })}>
          原形 {card.lemma_hint} →
        </button>
      )}

      <div className="flex gap-1 mt-2 flex-wrap">
        {CARD_SOURCES.map((s) => {
          const on = (q.source ?? card?.source) === s;
          return (
            <button
              key={s}
              className={"h-[20px] px-1.5 rounded-md border-none text-[11px] " + (on ? "bg-accentfill text-onaccent" : "bg-surface2 text-t2 hover:text-t1")}
              onClick={() => setQ({ word: headword, source: s, exact: true })}
            >
              {SOURCE_LABEL[s]}
            </button>
          );
        })}
      </div>

      {!card && !err && <p className="text-[12px] text-t3 mt-2 mb-0">查询中…</p>}
      {err && <p className="text-[12px] text-t3 mt-2 mb-0">{err}</p>}
      {card && (
        <>
          {card.source === "miss" && (
            <p className="text-[12px] text-t3 mt-2 mb-0">{q.source ? `${SOURCE_LABEL[q.source] ?? q.source}未收录这个词` : "各词典都没有收录"} · 可换个来源,或直接加入生词本</p>
          )}
          {card.senses.length > 0 && (
            <p className="text-[13px] leading-[1.6] text-t2 mt-2 mb-0">
              {card.senses.slice(0, 6).map((s, i) => <span key={i}>{s.pos && <b className="text-t3 font-medium">{s.pos}. </b>}{s.gloss}<br /></span>)}
            </p>
          )}
          {card.mt && <p className="text-[13px] leading-[1.6] text-t2 mt-1 mb-0"><span className="text-t3">译:</span>{card.mt}</p>}
          {card.web_trans.length > 0 && <p className="text-[13px] leading-[1.6] text-t2 mt-0.5 mb-0">网络释义:{card.web_trans.slice(0, 3).join(";")}</p>}
          {card.examples.length > 0 && (
            <>
              <div className="h-px bg-line my-2.5" />
              <p className="text-[11px] text-t3 m-0">词典例句</p>
              {card.examples.slice(0, 2).map((ex, i) => (
                <p key={i} className="text-[12px] italic text-t2 leading-[1.6] mt-1 mb-0">“{ex.en}”{ex.zh ? <span className="text-t3">{ex.zh}</span> : null}</p>
              ))}
            </>
          )}
          {sentence && (
            <>
              <div className="h-px bg-line my-2.5" />
              <p className="text-[11px] text-t3 m-0">本文例句</p>
              <p className="text-[12px] italic text-t2 leading-[1.6] mt-1 mb-0">“{sentence}”</p>
            </>
          )}
        </>
      )}
      {!hideAdd && (
        <div className="flex gap-2 mt-3 justify-end">
          <button className="btn" onClick={onClose}>{inline ? "关闭" : "忽略"}</button>
          <button className="btn primary" disabled={busy} onClick={add}>加入生词本{headword !== clicked ? ` · ${headword}` : ""}</button>
        </div>
      )}
    </div>
  );
}
