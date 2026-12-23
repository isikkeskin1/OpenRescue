import {
  AppWindow, Archive, Contact, Database, FileText, Image, LayoutGrid, List, MessageCircle, Music, Phone, Search, SearchX, Video, X,
  File as FileIcon, type IconNode,
} from "lucide";
import { api, errorText, type Failed, type Item, type Preview, type Query, type ResultPage, type SortKey } from "../api";
import { bytes, count, date, t } from "../i18n";
import { button, empty, fill, h, icon, iconButton, list, notice, tile } from "./dom";
import { confirm } from "./dialog";
import { runJob } from "./job";

const PAGE = 200;
const LIST_ROW = 48;
const CARD = 158;
/** Browsers stop laying out elements somewhat above this height. */
const TALLEST = 15_000_000;
/** Characters of picture data kept for the gallery. */
const THUMB_ROOM = 64_000_000;

const stateText: Record<string, string> = {
  existing: "Existing", deleted: "Deleted", backup_copy: "Backup copy",
  cached: "Cached", carved: "Found by content", superseded: "Older version", unknown: "Unclear",
};
const integrityText: Record<string, string> = { unchecked: "Not checked", valid: "Complete", partial: "Partial", corrupt: "Damaged" };
const levels = ["low", "medium", "high", "verified"];
const confidenceText: Record<string, string> = { low: "Low", medium: "Medium", high: "High", verified: "Verified" };
const label = (map: Record<string, string>, key: string) => t(map[key] ?? key);

const glyphs: [RegExp, IconNode, string][] = [
  [/photo|image/i, Image, "blue"], [/video/i, Video, "violet"], [/audio|music|voice/i, Music, "pink"],
  [/message|whatsapp/i, MessageCircle, "green"], [/contact/i, Contact, "amber"], [/call/i, Phone, "green"],
  [/document|note/i, FileText, "amber"], [/archive/i, Archive, "amber"], [/database/i, Database, "teal"], [/app/i, AppWindow, "violet"],
];
function glyphFor(category: string): [IconNode, string] {
  const g = glyphs.find(([re]) => re.test(category));
  return g ? [g[1], g[2]] : [FileIcon, ""];
}

export interface ResultOptions { exportTitle?: string }

/** Searchable, virtualised results as a list or gallery, with preview, selection and export. */
export function resultsView(session: number, config: ResultOptions = {}): HTMLElement {
  const query: Query = { search: "", category: null, state: null, sort: "name", desc: false, offset: 0, limit: PAGE };
  const selected = new Set<string>();
  const pages = new Map<number, Item[]>();
  let matched = 0;
  let version = 0;
  let cursor = 0;
  let gallery = false;
  /** Savable items that match the current search, once they were asked for. */
  let matching: Set<string> | null = null;
  /** How many of the selected items match it. */
  let here = 0;

  const search = h("input", { type: "search", placeholder: t("Search names and folders"), "aria-label": t("Search results") });
  const state = h("select", { "aria-label": t("Status") });
  const chips = h("div", { class: "chips", role: "group", "aria-label": t("Type") });
  const summary = h("span", { class: "num muted", role: "status" });
  const canvas = h("div", { class: "canvas", role: "presentation" });
  const spacer = h("div", { class: "spacer", role: "presentation" }, canvas);
  const body = h("div", { class: "grid-body", tabindex: "0", role: "grid", "aria-label": t("Results"), "aria-multiselectable": "true" }, spacer);
  const detail = h("aside", { class: "detail", "aria-label": t("Details") });
  const outcome = h("div", { class: "outcome" });
  const message = h("div", {});

  // Previews are fetched a few at a time and only for tiles still on screen.
  const thumbs = new Map<string, Preview>();
  const waiting: { id: string; el: HTMLElement }[] = [];
  let active = 0;
  let held = 0;
  const weight = (p: Preview) => (p.kind === "image" ? p.data.length : 100);
  async function pump(): Promise<void> {
    while (active < 4 && waiting.length) {
      const { id, el } = waiting.pop()!;
      if (!el.isConnected) continue;
      active++;
      void api.preview(session, id).then((p) => {
        thumbs.set(id, p);
        held += weight(p);
        for (const [old, gone] of thumbs) {
          if (held <= THUMB_ROOM || old === id) break;
          thumbs.delete(old);
          held -= weight(gone);
        }
        if (el.isConnected) picture(el, p);
      }).catch(() => {}).finally(() => { active--; void pump(); });
    }
  }
  function picture(el: HTMLElement, p: Preview): void {
    if (p.kind !== "image") return;
    const img = h("img", { alt: "", decoding: "async" });
    img.onload = () => fill(el, img);
    img.src = `data:${p.mime};base64,${p.data}`;
  }

  const columns: [SortKey, string][] = [["name", "Name"], ["size", "Size"], ["modified", "Modified"], ["state", "Status"], ["confidence", "Confidence"]];
  const heads = columns.map(([key, text]) => h("button", { type: "button", class: `col-${key}`, onclick: () => sort(key) }, t(text)));
  const all = h("input", { type: "checkbox", "aria-label": t("Select all matching items"), onchange: () => void toggleAll() });
  const head = h("div", { class: "grid-row grid-head" }, h("span", { class: "cell-check" }, all), h("span", {}), ...heads);
  const views = ([[false, "List", List], [true, "Gallery", LayoutGrid]] as [boolean, string, IconNode][]).map(([value, text, glyph]) =>
    iconButton(t(text), glyph, () => { gallery = value; body.scrollTop = 0; syncView(); move(cursor); }));
  function syncView(): void {
    views.forEach((v, i) => v.setAttribute("aria-pressed", String((i === 1) === gallery)));
    body.classList.toggle("gallery", gallery);
    head.classList.toggle("compact", gallery);
  }

  function sort(key: SortKey): void {
    query.desc = query.sort === key ? !query.desc : false;
    query.sort = key;
    void reload();
  }
  function paintHeads(): void {
    columns.forEach(([key, text], i) => {
      const on = query.sort === key;
      heads[i]!.textContent = t(text) + (on ? (query.desc ? " ↓" : " ↑") : "");
      heads[i]!.setAttribute("aria-pressed", String(on));
    });
  }
  async function reload(): Promise<void> {
    version++;
    pages.clear();
    matching = null;
    here = 0;
    if (selected.size) void recount();
    cursor = 0;
    body.scrollTop = 0;
    paintHeads();
    await load(0);
  }
  async function load(page: number): Promise<void> {
    if (pages.has(page)) return;
    const mine = version;
    pages.set(page, []);
    try {
      const r = await api.query(session, { ...query, offset: page * PAGE });
      if (mine !== version) return;
      pages.set(page, r.items);
      matched = r.matched;
      fill(message);
      if (page === 0) filters(r);
      summary.textContent = matched === r.total ? t("{n} items", { n: count(r.total) })
        : t("{n} of {total} items", { n: count(matched), total: count(r.total) });
      if (matched === 0) {
        fill(message, r.total === 0
          ? empty(SearchX, t("Nothing recoverable was found"), t("This method found no files. If the drive is a hard disk or memory card, searching by content may still find some."))
          : empty(SearchX, t("No items match"), t("Try a shorter search or another type.")));
      }
      root.classList.toggle("no-items", matched === 0);
      paint();
      if (page === 0) void show(itemAt(cursor));
    } catch (e) {
      if (mine === version) fill(message, notice("error", t("The results could not be read"), errorText(e)));
    }
  }
  function filters(r: ResultPage): void {
    const chip = (value: string | null, text: string, n: number) => h("button", {
      type: "button", class: "chip", "aria-pressed": String(query.category === value),
      onclick: () => { query.category = value; void reload(); },
    }, text, h("span", { class: "num" }, count(n)));
    fill(chips, chip(null, t("All"), r.total), ...r.categories.map(([k, n]) => chip(k, t(k), n)));
    fill(state, h("option", { value: "" }, t("Any status")),
      ...r.states.map(([k, n]) => h("option", { value: k }, `${label(stateText, k)} (${count(n)})`)));
    state.value = query.state ?? "";
  }
  const itemAt = (i: number): Item | undefined => pages.get(Math.floor(i / PAGE))?.[i % PAGE];
  const perRow = () => (gallery ? Math.max(1, Math.floor(((body.clientWidth || 640) - 16) / 150)) : 1);
  const rowHeight = () => (gallery ? CARD : LIST_ROW);

  /** Scroll position in rows' own pixels. Very long lists are squeezed to fit. */
  function squeeze(): number {
    const full = Math.ceil(matched / perRow()) * rowHeight();
    const view = body.clientHeight || 480;
    return full > TALLEST ? (full - view) / (TALLEST - view) : 1;
  }
  function paint(): void {
    const n = perRow();
    const size = rowHeight();
    spacer.style.height = `${Math.min(TALLEST, Math.ceil(matched / n) * size)}px`;
    const top = body.scrollTop * squeeze();
    body.setAttribute("aria-rowcount", String(Math.ceil(matched / n)));
    const first = Math.max(0, Math.floor(top / size) - 3);
    const last = first + Math.ceil((body.clientHeight || 480) / size) + 6;
    canvas.style.transform = `translateY(${body.scrollTop + first * size - top}px)`;
    canvas.style.setProperty("--per-row", String(n));
    waiting.length = 0;
    const out: Node[] = [];
    for (let i = first * n; i < Math.min(matched, last * n); i++) {
      const item = itemAt(i);
      if (!item) void load(Math.floor(i / PAGE));
      out.push(!item ? h("div", { class: gallery ? "card" : "grid-row", role: "row" }) : gallery ? card(item, i) : line(item, i));
    }
    canvas.replaceChildren(...out);
    all.checked = !!matching && here > 0 && here === matching.size;
    all.indeterminate = selected.size > 0 && !all.checked;
    void pump();
    paintBar();
  }
  function checkbox(item: Item): HTMLInputElement {
    const box = h("input", {
      type: "checkbox", tabindex: "-1", "aria-label": t("Select {name}", { name: item.name }), disabled: !item.exportable,
      onclick: (e: Event) => { e.stopPropagation(); toggle(item); },
    });
    box.checked = selected.has(item.id);
    return box;
  }
  const rowProps = (item: Item, i: number, cls: string) => ({
    class: `${cls}${i === cursor ? " current" : ""}`, role: "row", id: `r${session}-${i}`,
    "aria-selected": String(selected.has(item.id)), onclick: () => move(i),
    ondblclick: () => toggle(item),
  });
  function line(item: Item, i: number): HTMLElement {
    const [glyph, tone] = glyphFor(item.category);
    const folder = item.path && item.path !== item.name ? item.path : t(item.category);
    return h("div", rowProps(item, i, "grid-row"),
      h("span", { role: "gridcell", class: "cell-check" }, checkbox(item)),
      h("span", { role: "gridcell" }, tile(glyph, tone)),
      h("span", { role: "gridcell", class: "cell-name", title: item.path ?? item.name }, h("bdi", {}, item.name), h("small", {}, h("bdi", {}, folder))),
      h("span", { role: "gridcell", class: "num" }, bytes(item.size)),
      h("span", { role: "gridcell", class: "num" }, date(item.modified, false)),
      h("span", { role: "gridcell" }, label(stateText, item.state)),
      h("span", { role: "gridcell" }, h("span", { class: `pill ${item.confidence}` }, label(confidenceText, item.confidence))));
  }
  function card(item: Item, i: number): HTMLElement {
    const [glyph, tone] = glyphFor(item.category);
    const art = h("div", { class: `art ${tone}` }, icon(glyph, 30));
    const known = thumbs.get(item.id);
    if (known) picture(art, known);
    else if (/photo|image/i.test(item.category)) waiting.push({ id: item.id, el: art });
    return h("div", rowProps(item, i, "card"),
      h("div", { role: "gridcell" }, art, h("span", { class: "cell-check" }, checkbox(item)), h("span", { class: "card-name", title: item.name }, h("bdi", {}, item.name))));
  }
  function toggle(item: Item): void {
    if (!item.exportable) return;
    if (selected.delete(item.id)) here--;
    else { selected.add(item.id); here++; }
    paint();
  }
  async function toggleAll(): Promise<void> {
    await recount();
    if (!matching) return;
    const every = here === matching.size;
    for (const id of matching) if (every) selected.delete(id); else selected.add(id);
    here = every ? 0 : matching.size;
    paint();
  }
  async function recount(): Promise<void> {
    if (matching) return;
    const mine = version;
    try {
      const ids = new Set(await api.matchIds(session, { ...query }));
      if (mine !== version) return;
      matching = ids;
      here = [...selected].filter((id) => ids.has(id)).length;
      paint();
    } catch (e) {
      if (mine === version) fill(message, notice("error", t("The results could not be read"), errorText(e)));
    }
  }
  function move(i: number): void {
    if (!matched) return;
    cursor = Math.max(0, Math.min(matched - 1, i));
    const size = rowHeight();
    const top = Math.floor(cursor / perRow()) * size;
    const by = squeeze();
    const at = body.scrollTop * by;
    if (top < at) body.scrollTop = top / by;
    else if (body.clientHeight && top + size > at + body.clientHeight) body.scrollTop = (top + size - body.clientHeight) / by;
    body.setAttribute("aria-activedescendant", `r${session}-${cursor}`);
    paint();
    void show(itemAt(cursor));
  }

  let shown = "";
  async function show(item: Item | undefined): Promise<void> {
    if (!item) {
      shown = "";
      fill(detail, h("p", { class: "muted" }, t("Select an item to see how it was found.")));
      return;
    }
    if (shown === item.id) return;
    shown = item.id;
    const [glyph, tone] = glyphFor(item.category);
    const art = (text: string) => h("div", { class: `art ${tone}` }, icon(glyph, 34), text && h("span", {}, text));
    const pre = h("div", { class: "preview" }, art(""));
    const level = levels.indexOf(item.confidence);
    const fact = (k: string, v: string) => (v ? [h("dt", {}, k), h("dd", {}, h("bdi", {}, v))] : []);
    fill(detail, pre, h("h2", {}, h("bdi", {}, item.name)),
      h("div", { class: `meter ${item.confidence}` },
        h("div", { class: "bars", "aria-hidden": "true" }, ...levels.map((_, i) => h("i", { class: i <= level ? "on" : "" }))),
        h("span", {}, t("{level} confidence", { level: label(confidenceText, item.confidence) }))),
      item.notes.length > 0 && h("div", { class: "why" }, list(item.notes)),
      h("dl", {},
        ...fact(t("Location"), item.path ?? t("Unknown")), ...fact(t("Size"), bytes(item.size)), ...fact(t("Modified"), date(item.modified)),
        ...fact(t("Status"), label(stateText, item.state)), ...fact(t("Integrity"), label(integrityText, item.integrity)), ...fact(t("Method"), item.method)));
    try {
      const p = thumbs.get(item.id) ?? await api.preview(session, item.id);
      if (shown !== item.id) return;
      if (p.kind === "image") {
        const img = h("img", { alt: t("Preview of {name}", { name: item.name }) });
        img.onerror = () => fill(pre, art(t("This image is too damaged to display.")));
        img.src = `data:${p.mime};base64,${p.data}`;
        fill(pre, img);
      } else if (p.kind === "text") fill(pre, h("pre", { tabindex: "0" }, p.text));
      else if (p.kind === "fields") fill(pre, h("dl", { class: "fields" }, ...p.fields.flatMap(([k, v]) => [h("dt", {}, k), h("dd", {}, h("bdi", {}, v))])));
      else fill(pre, art(p.reason));
    } catch (e) {
      if (shown === item.id) fill(pre, art(errorText(e)));
    }
  }

  const exportBtn = button(config.exportTitle ?? t("Save selected"), () => void doExport(), "primary");
  const chosen = h("span", { class: "num", role: "status" });
  const bar = h("div", { class: "select-bar" }, iconButton(t("Clear selection"), X, () => { selected.clear(); here = 0; paint(); }), chosen, exportBtn);
  function paintBar(): void {
    const away = matching ? selected.size - here : 0;
    chosen.textContent = !selected.size ? "" : away
      ? t("{n} selected, {m} not in this list", { n: count(selected.size), m: count(away) }) : t("{n} selected", { n: count(selected.size) });
    bar.classList.toggle("open", selected.size > 0);
    bar.inert = selected.size === 0;
  }
  async function doExport(): Promise<void> {
    const dest = await api.pickFolder(t("Choose where to save"));
    if (!dest) return;
    try {
      const note = await api.checkSaving(session, null, dest);
      if (note && !(await confirm(t("Save here anyway?"), note, t("Save here"), t("Choose another place")))) return void doExport();
    } catch (e) {
      fill(outcome, notice("error", t("Nothing was saved"), errorText(e)));
      return;
    }
    exportBtn.disabled = true;
    const r = await runJob(outcome, api.exportItems(session, [...selected], dest));
    exportBtn.disabled = false;
    if (!r.export) {
      fill(outcome, notice(r.state === "cancelled" ? "info" : "error", r.state === "cancelled" ? t("Saving was cancelled") : t("Nothing was saved"), r.error?.message));
      return;
    }
    const { saved, failed, problems, dest: where } = r.export;
    const lines = (title: string, entries: Failed[]) => entries.length > 0 && h("details", { open: entries.length < 6 }, h("summary", {}, title),
      list([...entries.slice(0, 200).map((f) => `${f.name}: ${f.reason}`), ...(entries.length > 200 ? [t("and {n} more", { n: count(entries.length - 200) })] : [])]));
    fill(outcome, notice(failed.length || problems.length ? "warn" : "info",
      r.state === "cancelled" ? t("Cancelled after saving {n} items", { n: count(saved) }) : problems.length ? t("Saved {n} items", { n: count(saved) }) : t("Saved and verified {n} items", { n: count(saved) }),
      lines(t("{n} could not be saved", { n: count(failed.length) }), failed),
      lines(t("{n} were saved but are incomplete, damaged or doubtful", { n: count(problems.length) }), problems),
      button(t("Open folder"), () => void api.revealFolder(where))));
  }

  let timer = 0;
  search.addEventListener("input", () => {
    clearTimeout(timer);
    timer = window.setTimeout(() => { query.search = search.value; void reload(); }, 180);
  });
  state.addEventListener("change", () => { query.state = state.value || null; void reload(); });
  let queued = false;
  body.addEventListener("scroll", () => {
    if (queued) return;
    queued = true;
    requestAnimationFrame(() => { queued = false; paint(); });
  }, { passive: true });
  body.addEventListener("keydown", (e) => {
    const n = perRow();
    const step = n * Math.max(1, Math.floor(body.clientHeight / rowHeight()) - 1);
    const to: Record<string, number> = {
      ArrowDown: cursor + n, ArrowUp: cursor - n, PageDown: cursor + step, PageUp: cursor - step, Home: 0, End: matched - 1,
      ...(gallery ? { ArrowRight: cursor + 1, ArrowLeft: cursor - 1 } : {}),
    };
    if (e.key in to) { e.preventDefault(); move(to[e.key]!); }
    else if (e.key === " ") { e.preventDefault(); const it = itemAt(cursor); if (it) toggle(it); }
  });
  if ("ResizeObserver" in window) new ResizeObserver(() => { if (body.isConnected) paint(); }).observe(body);

  const root = h("section", { class: "results" },
    h("div", { class: "toolbar" }, h("div", { class: "search" }, icon(Search, 16), search), state, summary, h("div", { class: "segment small" }, ...views)),
    chips, outcome,
    h("div", { class: "result-main glass" }, h("div", { class: "grid" }, head, message, body), detail), bar);
  syncView();
  paintHeads();
  paintBar();
  void show(undefined);
  void load(0);
  return root;
}
