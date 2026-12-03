// 生词本面板:搜索(词 / 词形 / 释义)、按来源与到期筛选、排序;展开一行看完整查词卡与本文例句,
// 可改释义;导出 CSV / Anki 到「下载」目录。
import { useEffect, useMemo, useState } from "react";
import { Icon } from "./icons";
import * as api from "./api";
import { SheetPanel } from "./ui";
import { SOURCE_LABEL, sourceShort } from "./dictsources";
import { VocabCard } from "./vocabcard";
import type { VocabEntry } from "./types";

type Sort = "new" | "az" | "due";
type DueFilter = "all" | "due";

const SORTS: [Sort, string][] = [["new", "最新"], ["az", "A–Z"], ["due", "到期"]];

function escapeRe(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/** 例句里高亮词头与见过的词形 */
export function Highlight({ text, words }: { text: string; words: string[] }) {
  const ws = words.map((w) => w.trim()).filter(Boolean).sort((a, b) => b.length - a.length);
  if (!ws.length) return <>{text}</>;
  const re = new RegExp(`\\b(${ws.map(escapeRe).join("|")})\\b`, "gi");
  const parts = text.split(re);
  return <>{parts.map((p, i) => (i % 2 ? <mark key={i} className="bg-accentfill/20 text-t1 rounded-[3px] px-[1px]">{p}</mark> : p))}</>;
}

function formsOf(v: VocabEntry): string[] {
  return [v.lemma, ...v.forms.split(",")].filter(Boolean);
}

export function VocabBook({ onClose, onCount, onReview, say }: { onClose: () => void; onCount: (n: number) => void; onReview: () => void; say: (m: string) => void }) {
  const [due, setDue] = useState(0);
  const [items, setItems] = useState<VocabEntry[]>([]);
  const [query, setQuery] = useState("");
  const [source, setSource] = useState("");
  const [dueFilter, setDueFilter] = useState<DueFilter>("all");
  const [sort, setSort] = useState<Sort>("new");
  const [openId, setOpenId] = useState<number | null>(null);
  const [examples, setExamples] = useState<string[]>([]);
  const [editing, setEditing] = useState<{ id: number; definition: string; phonetic: string } | null>(null);
  const [exported, setExported] = useState<string | null>(null);

  const refresh = () => {
    api.vocabList().then((v) => { setItems(v); onCount(v.length); }).catch(() => {});
    api.reviewCount().then(setDue).catch(() => {});
  };
  useEffect(() => { refresh(); }, []); // eslint-disable-line react-hooks/exhaustive-deps

  const sources = useMemo(() => [...new Set(items.map((v) => v.source))].sort(), [items]);
  const now = Date.now() / 1000;
  const shown = useMemo(() => {
    const q = query.trim().toLowerCase();
    const list = items.filter((v) => {
      if (source && v.source !== source) return false;
      if (dueFilter === "due" && !(v.due_at != null && v.due_at <= now)) return false;
      if (!q) return true;
      return v.lemma.toLowerCase().includes(q) || v.forms.toLowerCase().split(",").some((f) => f.startsWith(q)) || v.definition.toLowerCase().includes(q);
    });
    if (sort === "az") list.sort((a, b) => a.lemma.localeCompare(b.lemma));
    else if (sort === "due") list.sort((a, b) => (a.due_at ?? Infinity) - (b.due_at ?? Infinity));
    else list.sort((a, b) => b.created_at - a.created_at);
    return list;
  }, [items, query, source, dueFilter, sort]); // eslint-disable-line react-hooks/exhaustive-deps

  const toggle = (v: VocabEntry) => {
    setEditing(null);
    if (openId === v.id) { setOpenId(null); return; }
    setOpenId(v.id);
    setExamples([]);
    api.vocabExamples(v.id).then(setExamples).catch(() => setExamples([]));
  };

  const saveEdit = async () => {
    if (!editing) return;
    try {
      await api.vocabUpdate(editing.id, editing.definition.trim(), editing.phonetic.trim());
      setEditing(null);
      refresh();
      say("释义已更新");
    } catch (e) {
      say(String(e));
    }
  };

  const doExport = async (format: "csv" | "anki") => {
    try {
      const path = await api.vocabExport(format);
      setExported(path);
      say(`已导出 ${path.split(/[\\/]/).pop()}`);
    } catch (e) {
      say(String(e));
    }
  };

  const foot = exported ? (
    <span className="flex items-center gap-2">
      <span className="truncate" title={exported}>已导出到「下载」:{exported.split(/[\\/]/).pop()}</span>
      <button className="border-none bg-transparent p-0 text-[11px] text-accenttx hover:underline shrink-0" onClick={() => api.revealPath(exported).catch((e) => say(String(e)))}>在访达中显示</button>
    </span>
  ) : (
    <span className="flex items-center gap-2">
      <span className="flex-1">点原文单词即可收藏 · 新词第二天开始复习</span>
      <button className="border-none bg-transparent p-0 text-[11px] text-t2 hover:text-t1 disabled:opacity-40" disabled={!items.length} title="导出为 CSV(Excel / Numbers)" onClick={() => doExport("csv")}>CSV</button>
      <button className="border-none bg-transparent p-0 text-[11px] text-t2 hover:text-t1 disabled:opacity-40" disabled={!items.length} title="导出为 Anki 文本(文件 → 导入)" onClick={() => doExport("anki")}>Anki</button>
    </span>
  );

  const pill = (on: boolean) => "h-[20px] px-1.5 rounded-md border-none text-[11px] " + (on ? "bg-accentfill text-onaccent" : "bg-surface2 text-t2 hover:text-t1");

  return (
    <SheetPanel title="生词本" count={items.length} onClose={onClose} foot={foot} wide>
      <button className={"btn justify-center " + (due > 0 ? "primary" : "")} disabled={items.length === 0} onClick={onReview}>
        {due > 0 ? `复习(${due} 个待复习)` : "复习 · 暂无到期"}
      </button>
      {items.length > 0 && (
        <div className="flex flex-col gap-1.5">
          <div className="flex items-center gap-1.5 h-[26px] px-2 rounded-md bg-surface2">
            <Icon n="search" size={12} />
            <input
              className="border-none outline-none bg-transparent w-full text-[12px] text-t1 placeholder:text-t3"
              placeholder="搜索单词、词形或释义"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              spellCheck={false}
            />
            {query && <button className="tbtn !w-4 !h-4" title="清除" onClick={() => setQuery("")}><Icon n="x" size={10} /></button>}
          </div>
          <div className="flex items-center gap-1 flex-wrap">
            <button className={pill(dueFilter === "due")} onClick={() => setDueFilter(dueFilter === "due" ? "all" : "due")}>到期</button>
            {sources.length > 1 && sources.map((s) => (
              <button key={s} className={pill(source === s)} title={SOURCE_LABEL[s] ?? s} onClick={() => setSource(source === s ? "" : s)}>{sourceShort(s)}</button>
            ))}
            <span className="flex-1" />
            <select className="field !h-[20px] !text-[11px] !px-1" value={sort} onChange={(e) => setSort(e.target.value as Sort)} title="排序">
              {SORTS.map(([k, l]) => <option key={k} value={k}>{l}</option>)}
            </select>
          </div>
        </div>
      )}
      <div className="flex-1 overflow-y-auto flex flex-col gap-0.5">
        {shown.map((v) => {
          const open = openId === v.id;
          const isDue = v.due_at != null && v.due_at <= now;
          return (
            <div key={v.id} className={"group py-1.5 px-2 rounded-md flex flex-col gap-0.5 " + (open ? "bg-surface2" : "hover:bg-surface2")}>
              <div className="text-[13px] text-t1 flex items-center gap-1.5 cursor-default" onClick={() => toggle(v)}>
                <span>{v.lemma}</span>
                {v.phonetic && <span className="text-t3 text-[11px]">/{v.phonetic}/</span>}
                {isDue && <span className="w-1.5 h-1.5 rounded-full bg-accentfill" title="待复习" />}
                <span className="flex-1" />
                <span className="text-[11px] text-t3">{sourceShort(v.source)} · {v.examples} 例句</span>
                <button className="tbtn !w-5 !h-5 opacity-0 group-hover:opacity-100" title="删除" onClick={(e) => { e.stopPropagation(); api.vocabDelete(v.id).then(refresh); if (open) setOpenId(null); say("已删除"); }}><Icon n="x" size={11} /></button>
              </div>
              {editing?.id === v.id ? (
                <div className="flex flex-col gap-1.5 mt-1">
                  <input className="field !text-[12px]" placeholder="音标" value={editing.phonetic} onChange={(e) => setEditing({ ...editing, phonetic: e.target.value })} spellCheck={false} />
                  <textarea
                    className="field !h-auto !py-1 !text-[12px] leading-[1.5] resize-y"
                    rows={3}
                    value={editing.definition}
                    autoFocus
                    onChange={(e) => setEditing({ ...editing, definition: e.target.value })}
                    onKeyDown={(e) => { if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) saveEdit(); if (e.key === "Escape") setEditing(null); }}
                  />
                  <div className="flex justify-end gap-1.5">
                    <button className="btn" onClick={() => setEditing(null)}>取消</button>
                    <button className="btn primary" onClick={saveEdit}>保存</button>
                  </div>
                </div>
              ) : (
                <div className="text-[12px] text-t2" onClick={() => toggle(v)}>
                  {open ? v.definition || "(无释义)" : <>{v.definition.slice(0, 90)}{v.definition.length > 90 ? "…" : ""}</>}
                </div>
              )}
              {open && (
                <div className="flex flex-col gap-1.5 mt-1">
                  {v.forms && <div className="text-[11px] text-t3">见过的词形:{v.forms.split(",").join(" · ")}</div>}
                  {examples.map((ex, i) => (
                    <div key={i} className="text-[12px] text-t2 leading-[1.6] pl-2 border-l-2 border-line selectable">
                      “<Highlight text={ex.length > 300 ? ex.slice(0, 300) + "…" : ex} words={formsOf(v)} />”
                    </div>
                  ))}
                  {editing?.id !== v.id && (
                    <div className="flex gap-3">
                      <button className="border-none bg-transparent p-0 text-[11px] text-accenttx hover:underline" onClick={() => setEditing({ id: v.id, definition: v.definition, phonetic: v.phonetic })}>编辑释义</button>
                    </div>
                  )}
                  <VocabCard word={v.lemma} inline hideAdd onClose={() => setOpenId(null)} />
                </div>
              )}
            </div>
          );
        })}
        {items.length === 0 && <div className="p-2 text-t3 text-[12px]">还没有生词 · 阅读时点任意英文词收藏</div>}
        {items.length > 0 && shown.length === 0 && <div className="p-2 text-t3 text-[12px]">没有匹配的生词</div>}
      </div>
    </SheetPanel>
  );
}
