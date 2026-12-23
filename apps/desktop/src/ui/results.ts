import { api, errorText, type Item, type Query, type ResultPage, type SortKey } from "../api";
import { bytes, count, date, t } from "../i18n";
import { button, fill, h, list, notice } from "./dom";
import { runJob } from "./job";

const ROW = 34;
const PAGE = 200;

const stateText: Record<string, string> = {
  existing: "Existing", deleted: "Deleted", backup_copy: "Backup copy",
  cached: "Cached", carved: "Found by content", superseded: "Older version",
};
const integrityText: Record<string, string> = {
  unchecked: "Not checked", valid: "Complete", partial: "Partial", corrupt: "Damaged",
};
const confidenceText: Record<string, string> = {
  low: "Low", medium: "Medium", high: "High", verified: "Verified",
};
const label = (map: Record<string, string>, key: string) => t(map[key] ?? key);

export interface ResultOptions { exportTitle?: string }

/** Searchable, virtualised result list with preview, selection and export. */
export function resultsView(session: number, config: ResultOptions = {}): HTMLElement {
  const query: Query = { search: "", category: null, state: null, sort: "name", desc: false, offset: 0, limit: PAGE };
  const selected = new Set<string>();
  const pages = new Map<number, Item[]>();
  let matched = 0;
  let version = 0;
  let cursor = 0;

  const search = h("input", { type: "search", placeholder: t("Search names and folders"), "aria-label": t("Search results") });
  const category = h("select", { "aria-label": t("Type") });
  const state = h("select", { "aria-label": t("Status") });
  const summary = h("span", { class: "muted num", role: "status" });
  const rows = h("div", { class: "rows", role: "presentation" });
  const spacer = h("div", { class: "spacer", role: "presentation" }, rows);
  const body = h("div", {
    class: "grid-body", tabindex: "0", role: "grid", "aria-label": t("Results"), "aria-multiselectable": "true",
  }, spacer);
  const detail = h("aside", { class: "detail", "aria-label": t("Details") });
  const footer = h("div", { class: "result-foot" });
  const outcome = h("div", {});
  const message = h("div", {});

  const columns: [SortKey, string][] = [
    ["name", "Name"], ["size", "Size"], ["modified", "Modified"], ["state", "Status"], ["confidence", "Confidence"],
  ];
  const heads = columns.map(([key, text]) =>
    h("button", { type: "button", class: `col-${key}`, onclick: () => sort(key) }, t(text)));
  const all = h("input", { type: "checkbox", "aria-label": t("Select all matching items"), onchange: () => void toggleAll() });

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
      fill(message, );
      if (page === 0) fillFilters(r);
      summary.textContent = matched === r.total ? t("{n} items", { n: count(r.total) })
        : t("{n} of {total} items", { n: count(matched), total: count(r.total) });
      if (matched === 0) {
        fill(message, h("p", { class: "empty" }, r.total === 0
          ? t("Nothing recoverable was found with this method.") : t("No items match these filters.")));
      }
      paint();
      if (page === 0) void show(itemAt(cursor));
    } catch (e) {
      if (mine === version) fill(message, notice("error", t("The results could not be read"), errorText(e)));
    }
  }
  function fillFilters(r: ResultPage): void {
    const options = (el: HTMLSelectElement, first: string, data: [string, number][], value: string | null, name: (k: string) => string) => {
      fill(el, h("option", { value: "" }, first),
        ...data.map(([k, n]) => h("option", { value: k }, `${name(k)} (${count(n)})`)));
      el.value = value ?? "";
    };
    options(category, t("All types"), r.categories, query.category, (k) => t(k));
    options(state, t("Any status"), r.states, query.state, (k) => label(stateText, k));
  }
  const itemAt = (i: number): Item | undefined => pages.get(Math.floor(i / PAGE))?.[i % PAGE];

  function paint(): void {
    spacer.style.height = `${matched * ROW}px`;
    body.setAttribute("aria-rowcount", String(matched));
    const height = body.clientHeight || 480;
    const from = Math.max(0, Math.floor(body.scrollTop / ROW) - 6);
    const to = Math.min(matched, from + Math.ceil(height / ROW) + 12);
    rows.style.transform = `translateY(${from * ROW}px)`;
    const out: Node[] = [];
    for (let i = from; i < to; i++) {
      const item = itemAt(i);
      if (!item) void load(Math.floor(i / PAGE));
      out.push(item ? row(item, i) : h("div", { class: "grid-row loading", role: "row" }));
    }
    fill(rows, ...out);
    all.checked = matched > 0 && selected.size >= matched;
    all.indeterminate = selected.size > 0 && !all.checked;
    paintFooter();
  }
  function row(item: Item, i: number): HTMLElement {
    const box = h("input", {
      type: "checkbox", tabindex: "-1", "aria-label": t("Select {name}", { name: item.name }), disabled: !item.exportable,
      onclick: (e: Event) => { e.stopPropagation(); toggle(item); },
    });
    box.checked = selected.has(item.id);
    return h("div", {
      class: `grid-row${i === cursor ? " current" : ""}`, role: "row", id: `r${session}-${i}`,
      "aria-rowindex": i + 1, "aria-selected": selected.has(item.id), onclick: () => move(i),
    },
      h("span", { role: "gridcell" }, box),
      h("span", { role: "gridcell", class: "name", title: item.path ?? item.name }, h("bdi", {}, item.name)),
      h("span", { role: "gridcell", class: "num" }, bytes(item.size)),
      h("span", { role: "gridcell", class: "num" }, date(item.modified)),
      h("span", { role: "gridcell" }, label(stateText, item.state)),
      h("span", { role: "gridcell", class: `conf ${item.confidence}` }, label(confidenceText, item.confidence)));
  }
  function toggle(item: Item): void {
    if (!item.exportable) return;
    if (!selected.delete(item.id)) selected.add(item.id);
    paint();
  }
  async function toggleAll(): Promise<void> {
    if (selected.size) selected.clear();
    else for (const id of await api.matchIds(session, query)) selected.add(id);
    paint();
  }
  function move(i: number): void {
    if (!matched) return;
    cursor = Math.max(0, Math.min(matched - 1, i));
    const top = cursor * ROW;
    if (top < body.scrollTop) body.scrollTop = top;
    else if (body.clientHeight && top + ROW > body.scrollTop + body.clientHeight) body.scrollTop = top + ROW - body.clientHeight;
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
    const pre = h("div", { class: "preview" }, h("span", { class: "muted" }, t("Loading preview")));
    const fact = (k: string, v: string) => v ? [h("dt", {}, k), h("dd", {}, h("bdi", {}, v))] : [];
    fill(detail, pre, h("h2", {}, h("bdi", {}, item.name)),
      h("dl", {},
        ...fact(t("Location"), item.path ?? t("Unknown")),
        ...fact(t("Size"), bytes(item.size)),
        ...fact(t("Status"), label(stateText, item.state)),
        ...fact(t("Integrity"), label(integrityText, item.integrity)),
        ...fact(t("Confidence"), label(confidenceText, item.confidence)),
        ...fact(t("Method"), item.method)),
      item.notes.length ? list(item.notes) : null);
    try {
      const p = await api.preview(session, item.id);
      if (shown !== item.id) return;
      if (p.kind === "image") {
        const img = h("img", { alt: t("Preview of {name}", { name: item.name }) });
        img.onerror = () => fill(pre, h("span", { class: "muted" }, t("This image is too damaged to display.")));
        img.src = `data:${p.mime};base64,${p.data}`;
        fill(pre, img);
      } else if (p.kind === "text") fill(pre, h("pre", {}, p.text));
      else if (p.kind === "fields") {
        fill(pre, h("dl", {}, ...p.fields.flatMap(([k, v]) => [h("dt", {}, k), h("dd", {}, h("bdi", {}, v))])));
      } else fill(pre, h("span", { class: "muted" }, p.reason));
    } catch (e) {
      if (shown === item.id) fill(pre, h("span", { class: "muted" }, errorText(e)));
    }
  }

  const exportBtn = button(config.exportTitle ?? t("Save selected"), () => void doExport(), "primary");
  const chosen = h("span", { class: "num" });
  footer.append(chosen, exportBtn);
  function paintFooter(): void {
    chosen.textContent = selected.size ? t("{n} selected", { n: count(selected.size) }) : t("Nothing selected");
    exportBtn.disabled = selected.size === 0;
  }
  async function doExport(): Promise<void> {
    const dest = await api.pickFolder(t("Choose where to save"));
    if (!dest) return;
    exportBtn.disabled = true;
    const r = await runJob(outcome, api.exportItems(session, [...selected], dest));
    paintFooter();
    if (!r.export) {
      fill(outcome, notice(r.state === "cancelled" ? "info" : "error",
        r.state === "cancelled" ? t("Saving was cancelled") : t("Nothing was saved"), r.error?.message));
      return;
    }
    const { saved, failed, dest: where } = r.export;
    const title = r.state === "cancelled" ? t("Cancelled after saving {n} items", { n: count(saved) })
      : t("Saved and verified {n} items", { n: count(saved) });
    fill(outcome, notice(failed.length ? "warn" : "info", title,
      failed.length ? h("details", {}, h("summary", {}, t("{n} could not be saved", { n: count(failed.length) })),
        list(failed.slice(0, 200).map((f) => `${f.name}: ${f.reason}`))) : null,
      button(t("Open folder"), () => void api.revealFolder(where), "quiet")));
  }

  let timer = 0;
  search.addEventListener("input", () => {
    clearTimeout(timer);
    timer = window.setTimeout(() => { query.search = search.value; void reload(); }, 180);
  });
  category.addEventListener("change", () => { query.category = category.value || null; void reload(); });
  state.addEventListener("change", () => { query.state = state.value || null; void reload(); });
  body.addEventListener("scroll", () => paint(), { passive: true });
  body.addEventListener("keydown", (e) => {
    const step = Math.max(1, Math.floor(body.clientHeight / ROW) - 1);
    const to: Record<string, number> = {
      ArrowDown: cursor + 1, ArrowUp: cursor - 1, PageDown: cursor + step, PageUp: cursor - step, Home: 0, End: matched - 1,
    };
    if (e.key in to) { e.preventDefault(); move(to[e.key]!); }
    else if (e.key === " ") { e.preventDefault(); const it = itemAt(cursor); if (it) toggle(it); }
  });

  paintHeads();
  void show(undefined);
  void load(0);
  return h("section", { class: "results" },
    h("div", { class: "filters" }, search, category, state, summary),
    h("div", { class: "result-main" },
      h("div", { class: "grid" }, h("div", { class: "grid-row grid-head" }, h("span", {}, all), ...heads), message, body),
      detail),
    outcome, footer);
}
