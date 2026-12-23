import { ArrowUpRight, ChevronRight, Download, File, Folder, FolderOpen, Info, Plug, RefreshCw, Smartphone, Upload } from "lucide";
import { api, errorText, type AdbDevice, type AdbStatus, type RemoteEntry } from "../api";
import { bytes, count, date, t } from "../i18n";
import { button, empty, fill, group, h, header, icon, iconButton, list, loading, notice, row, rows, subhead, tile } from "../ui/dom";
import { runJob } from "../ui/job";
import { leaving } from "../ui/leave";
import type { PageHost } from "../main";

const ROOT = "/sdcard";

export function androidPage(_host: PageHost): HTMLElement {
  const page = h("div", { class: "page" });
  const refresh = () => iconButton(t("Refresh"), RefreshCw, () => void start());

  async function start(): Promise<void> {
    const content = h("div", { class: "stack" }, loading(t("Looking for devices")));
    fill(page, header(t("Android"), t("Copy files to and from shared storage. Private app data and deleted files are not reachable this way."), refresh()), content);
    try { paint(content, await api.adbStatus()); }
    catch (e) { fill(content, notice("error", t("Android devices could not be checked"), errorText(e)), button(t("Try again"), () => void start())); }
  }
  function paint(content: HTMLElement, s: AdbStatus): void {
    if (!s.server) {
      const begin = async () => {
        try { await api.adbStart(); await start(); }
        catch (e) { fill(content, notice("error", t("It could not be started"), errorText(e)), button(t("Back"), () => void start())); }
      };
      fill(content, s.adb_path
        ? empty(Plug, t("Android Debug Bridge is not running"), s.adb_path, button(t("Start it"), () => void begin(), "primary"))
        : empty(Plug, t("Android Debug Bridge is not installed"),
          t("OpenRescue uses Google's Platform Tools to talk to Android devices, and their terms do not allow us to include them. Install them, then refresh."),
          button(t("Get Platform Tools"), () => void api.openLink("https://developer.android.com/tools/releases/platform-tools"), "primary", {}, ArrowUpRight)));
      return;
    }
    fill(content, s.devices.length
      ? group(t("Connected devices"), rows(...s.devices.map((d) => row(Smartphone, d.model || t("Android device"),
        h("span", {}, h("i", { class: `dot ${d.ready ? "good" : "wait"}` }), d.hint),
        button(t("Open"), () => void browse(d, ROOT), "plain", { disabled: !d.ready, "aria-label": t("Open {name}", { name: d.model }) }), d.ready ? "green" : ""))))
      : empty(Smartphone, t("No device is connected"),
        h("ol", { class: "steps" }, ...[t("Connect the phone with a USB data cable."), t("On the phone, open Settings, About phone, and tap Build number seven times."),
          t("In Developer options, turn on USB debugging."), t("Unlock the phone and accept the prompt that appears.")].map((s) => h("li", {}, s))),
        button(t("Look again"), () => void start(), "primary")));
  }
  async function browse(d: AdbDevice, path: string): Promise<void> {
    const area = h("div", {});
    const files = h("div", { class: "glass files" }, loading(t("Reading folder")));
    const facts = h("div", { hidden: true });
    const info = iconButton(t("Device information"), Info, () => void (async () => {
      facts.hidden = !facts.hidden;
      info.setAttribute("aria-expanded", String(!facts.hidden));
      if (facts.hidden || facts.childElementCount) return;
      try {
        const r = await api.adbDetails(d.id);
        fill(facts, h("div", { class: "glass facts" }, ...r.rows.map(([k, v]) => h("div", {}, h("span", {}, t(k)), h("strong", {}, h("bdi", {}, v))))));
      } catch (e) { fill(facts, notice("error", t("The device did not answer"), errorText(e))); }
    })(), { "aria-expanded": "false" });
    const chosen = new Set<string>();
    const pull = button(t("Copy to computer"), () => void transfer(async () => {
      const dest = await api.pickFolder(t("Choose where to save"));
      return dest ? api.adbPull(d.id, [...chosen], dest) : null;
    }), "primary", { disabled: true }, Download);
    const push = button(t("Copy files here"), () => void transfer(async () => {
      const src = await api.pickFiles(t("Choose files to copy to the phone"));
      return src.length ? api.adbPush(d.id, src, path) : null;
    }, true), "plain", {}, Upload);
    async function transfer(begin: () => Promise<number | null>, again = false): Promise<void> {
      try {
        const id = await begin();
        if (id === null) return;
        const s = await runJob(area, Promise.resolve(id));
        if (again) await refill();
        fill(area, s.export
          ? notice(s.export.failed.length ? "warn" : "info", t("Copied {n} files", { n: count(s.export.saved) }), s.export.failed.length > 0 && list(s.export.failed.map((f) => `${f.name}: ${f.reason}`)))
          : notice(s.state === "cancelled" ? "info" : "error", s.state === "cancelled" ? t("Copy cancelled") : t("The copy failed"), s.error?.message));
      } catch (e) { fill(area, notice("error", t("The copy failed"), errorText(e))); }
    }
    const parts = path.slice(ROOT.length).split("/").filter(Boolean);
    const crumbs = h("nav", { class: "crumbs", "aria-label": t("Folder") },
      ...[t("Shared storage"), ...parts].flatMap((name, i) => {
        const to = [ROOT, ...parts.slice(0, i)].join("/");
        return [i > 0 && icon(ChevronRight, 14), i === parts.length ? h("strong", {}, h("bdi", {}, name)) : h("button", { type: "button", onclick: () => leaving(() => void browse(d, to)) }, h("bdi", {}, name))];
      }));
    fill(page, subhead(d.model, "", () => void start(), info, push, pull), facts, crumbs, area, files);
    async function refill(): Promise<void> {
      try {
        const entries = await api.adbList(d.id, path);
        fill(files, ...(entries.length ? entries.map(entry) : [empty(FolderOpen, t("Nothing here"), t("This folder is empty, or the phone does not allow access to it."))]));
      } catch (e) { fill(files, notice("error", t("This folder could not be read"), errorText(e))); }
    }
    function entry(e: RemoteEntry): HTMLElement {
      const box = h("input", { type: "checkbox", "aria-label": t("Select {name}", { name: e.name }) });
      box.checked = chosen.has(e.path);
      box.addEventListener("change", () => { if (box.checked) chosen.add(e.path); else chosen.delete(e.path); pull.disabled = !chosen.size; });
      return h("div", { class: "row file" }, box, tile(e.dir ? Folder : File, e.dir ? "blue" : ""),
        e.dir ? h("button", { type: "button", class: "link", onclick: () => leaving(() => void browse(d, e.path)) }, h("bdi", {}, e.name)) : h("bdi", { class: "link" }, e.name),
        h("span", { class: "num" }, e.dir ? "" : bytes(e.size)), h("span", { class: "num" }, date(e.modified)));
    }
    await refill();
  }
  void start();
  return page;
}
