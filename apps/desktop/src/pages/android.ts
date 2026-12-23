import { ChevronUp, File, Folder } from "lucide";
import { api, errorText, type AdbDevice, type AdbStatus, type RemoteEntry } from "../api";
import { bytes, count, date, t } from "../i18n";
import { button, fill, h, header, icon, list, notice } from "../ui/dom";
import { runJob } from "../ui/job";
import type { PageHost } from "../main";

const ROOT = "/sdcard";

export function androidPage(_host: PageHost): HTMLElement {
  const content = h("div", { class: "stack" });
  const root = h("div", { class: "page" },
    header(t("Android"), t("Copy files to and from shared storage. Private app data and deleted files are not reachable this way.")), content);

  async function start(): Promise<void> {
    fill(content, h("p", { class: "muted" }, t("Looking for devices")));
    try { paint(await api.adbStatus()); }
    catch (e) { fill(content, notice("error", t("Android devices could not be checked"), errorText(e)), button(t("Try again"), () => void start())); }
  }
  function paint(s: AdbStatus): void {
    if (!s.server) {
      fill(content, s.adb_path
        ? h("div", { class: "empty" }, h("h2", {}, t("Android Debug Bridge is not running")), h("p", {}, h("bdi", {}, s.adb_path)),
          button(t("Start it"), () => void (async () => {
            try { await api.adbStart(); await start(); }
            catch (e) { fill(content, notice("error", t("It could not be started"), errorText(e)), button(t("Back"), () => void start())); }
          })(), "primary"))
        : h("div", { class: "empty" }, h("h2", {}, t("Android Debug Bridge is not installed")),
          h("p", {}, t("OpenRescue uses Google's Platform Tools to talk to Android devices, and their terms do not allow us to include them. Install them, then refresh.")),
          button(t("Get Platform Tools"), () => void api.openLink("https://developer.android.com/tools/releases/platform-tools"), "primary")),
        button(t("Refresh"), () => void start(), "quiet"));
      return;
    }
    fill(content, s.devices.length
      ? h("div", { class: "list", role: "list" }, ...s.devices.map((d) => h("div", { class: "list-row", role: "listitem" },
        h("div", {}, h("strong", {}, h("bdi", {}, d.model || t("Android device"))), h("span", { class: "muted" }, d.hint)),
        button(t("Open"), () => void browse(d, ROOT), "plain", { disabled: !d.ready, "aria-label": t("Open {name}", { name: d.model }) }))))
      : h("div", { class: "empty" }, h("h2", {}, t("No device is connected")),
        list([t("Connect the phone with a USB data cable."), t("On the phone, open Settings, About phone, and tap Build number seven times."),
          t("In Developer options, turn on USB debugging."), t("Unlock the phone and accept the prompt that appears.")])),
      button(t("Refresh"), () => void start(), "quiet"));
  }
  async function browse(d: AdbDevice, path: string): Promise<void> {
    const area = h("div", {});
    const files = h("div", { class: "list files" }, h("p", { class: "muted" }, t("Reading folder")));
    const facts = h("details", {}, h("summary", {}, t("Device information")));
    facts.addEventListener("toggle", () => void (async () => {
      if (!facts.open || facts.childElementCount > 1) return;
      try {
        const r = await api.adbDetails(d.id);
        facts.append(h("dl", {}, ...r.rows.flatMap(([k, v]) => [h("dt", {}, t(k)), h("dd", {}, h("bdi", {}, v))])));
      } catch (e) { facts.append(h("p", {}, errorText(e))); }
    })());
    const chosen = new Set<string>();
    const pull = button(t("Copy to computer"), () => void transfer(async () => {
      const dest = await api.pickFolder(t("Choose where to save"));
      return dest ? api.adbPull(d.id, [...chosen], dest) : null;
    }), "primary", { disabled: true });
    const push = button(t("Copy files here"), () => void transfer(async () => {
      const src = await api.pickFiles(t("Choose files to copy to the phone"));
      return src.length ? api.adbPush(d.id, src, path) : null;
    }, true));
    async function transfer(begin: () => Promise<number | null>, refresh = false): Promise<void> {
      try {
        const id = await begin();
        if (id === null) return;
        const s = await runJob(area, Promise.resolve(id));
        if (refresh) await refill();
        fill(area, s.export
          ? notice(s.export.failed.length ? "warn" : "info", t("Copied {n} files", { n: count(s.export.saved) }), s.export.failed.length ? list(s.export.failed.map((f) => `${f.name}: ${f.reason}`)) : null)
          : notice(s.state === "cancelled" ? "info" : "error", s.state === "cancelled" ? t("Copy cancelled") : t("The copy failed"), s.error?.message));
      } catch (e) { fill(area, notice("error", t("The copy failed"), errorText(e))); }
    }
    const up = h("button", { type: "button", class: "btn quiet", disabled: path === ROOT, "aria-label": t("Parent folder"), onclick: () => void browse(d, path.slice(0, path.lastIndexOf("/")) || ROOT) }, icon(ChevronUp));
    fill(content, 
      h("div", { class: "row" }, h("h2", {}, h("bdi", {}, d.model)), button(t("All devices"), () => void start(), "quiet")),
      facts, h("div", { class: "row" }, h("div", { class: "path" }, up, h("bdi", {}, path)), h("div", { class: "actions" }, push, pull)), area, files);
    async function refill(): Promise<void> {
      try {
        const entries = await api.adbList(d.id, path);
        fill(files, ...(entries.length ? entries.map(entry) : [h("p", { class: "empty" }, t("This folder is empty, or the phone does not allow access to it."))]));
      } catch (e) { fill(files, notice("error", t("This folder could not be read"), errorText(e))); }
    }
    function entry(e: RemoteEntry): HTMLElement {
      const box = h("input", { type: "checkbox", "aria-label": t("Select {name}", { name: e.name }) });
      box.checked = chosen.has(e.path);
      box.addEventListener("change", () => { if (box.checked) chosen.add(e.path); else chosen.delete(e.path); pull.disabled = !chosen.size; });
      return h("div", { class: "list-row file" }, box, icon(e.dir ? Folder : File, 16),
        e.dir ? h("button", { type: "button", class: "link", onclick: () => void browse(d, e.path) }, h("bdi", {}, e.name)) : h("bdi", { class: "name" }, e.name),
        h("span", { class: "num muted" }, e.dir ? "" : bytes(e.size)), h("span", { class: "num muted" }, date(e.modified)));
    }
    await refill();
  }
  void start();
  return root;
}
