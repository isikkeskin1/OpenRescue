import { api, errorCode, errorText, type Partition, type StorageInfo, type Target, type Volume } from "../api";
import { bytes, t } from "../i18n";
import { button, fill, h, header, list, notice } from "../ui/dom";
import { runJob } from "../ui/job";
import { resultsView } from "../ui/results";
import type { PageHost } from "../main";

const kinds: Record<string, string> = {
  fixed: "Internal or fixed drive", removable: "Removable drive", network: "Network drive", optical: "Optical drive",
};

export function storagePage(host: PageHost): HTMLElement {
  const content = h("div", { class: "stack" });
  const root = h("div", { class: "page" },
    header(t("Drives and disk images"), t("Find deleted and lost files. The drive being recovered is only read, never changed."),
      button(t("Open disk image"), () => void pickImage())),
    content);

  async function pickImage(): Promise<void> {
    const path = await api.pickFile(t("Disk images"), ["img", "dd", "raw", "bin", "iso", "001"]);
    if (path) void inspect({ kind: "image", path }, path);
  }
  async function start(): Promise<void> {
    host.setSession(null);
    fill(content, h("p", { class: "muted" }, t("Looking for drives")));
    try {
      const volumes = (await api.volumes()).filter((v) => v.kind !== "network");
      fill(content, 
        notice("info", t("Stop using the drive that lost the files."),
          h("p", {}, t("Anything saved to it can overwrite what you want back. Save recovered files to a different drive."))),
        volumes.length ? h("div", { class: "list", role: "list" }, ...volumes.map(row))
          : h("p", { class: "empty" }, t("No drives were found. Connect one, or open a disk image.")),
        button(t("Refresh"), () => void start(), "quiet"));
    } catch (e) {
      fill(content, notice("error", t("Drives could not be listed"), errorText(e)), button(t("Try again"), () => void start()));
    }
  }
  function row(v: Volume): HTMLElement {
    const name = v.label ? `${v.label} (${v.root.replace("\\", "")})` : v.root;
    return h("div", { class: "list-row", role: "listitem" },
      h("div", {}, h("strong", {}, h("bdi", {}, name)), h("span", { class: "muted" }, [t(kinds[v.kind] ?? v.kind), v.filesystem].filter(Boolean).join(" · "))),
      h("span", { class: "num muted" }, v.total ? t("{free} free of {total}", { free: bytes(v.free), total: bytes(v.total) }) : t("No media")),
      button(t("Choose"), () => void inspect({ kind: "volume", root: v.root }, name), "plain", { disabled: !v.total, "aria-label": t("Choose {name}", { name }) }));
  }
  async function inspect(target: Target, name: string): Promise<void> {
    fill(content, h("p", { class: "muted" }, t("Reading the drive layout")));
    try {
      options(target, name, await api.inspect(target));
    } catch (e) {
      const admin = errorCode(e) === "permission";
      fill(content, 
        notice("error", admin ? t("Administrator rights are needed") : t("This could not be opened"), h("p", {}, errorText(e)),
          admin ? h("p", {}, t("Close OpenRescue, right-click it and choose Run as administrator. Disk images can be opened without this.")) : null),
        button(t("Back"), () => void start()));
    }
  }
  function options(target: Target, name: string, info: StorageInfo): void {
    let part: number | null = null;
    const check = (id: string, text: string, hint: string, on: boolean) => {
      const input = h("input", { type: "checkbox", id });
      input.checked = on;
      return { input, el: h("div", { class: "check" }, input, h("label", { for: id }, h("strong", {}, text), h("span", {}, hint))) };
    };
    const undelete = check("m-undelete", t("Deleted files"), t("Uses what the file system still remembers. Keeps names and folders. FAT, exFAT and NTFS."), true);
    const carve = check("m-carve", t("Search by content"), t("Reads everything and recognises files by their structure. Slower. Names are lost."), false);
    const existing = check("m-existing", t("Include files that are not deleted"), t("Useful when the drive no longer opens normally."), false);
    const go = button(t("Start scan"), () => void scan(), "primary");
    const sync = () => { go.disabled = !undelete.input.checked && !carve.input.checked; existing.input.disabled = !undelete.input.checked; };
    [undelete, carve].forEach((c) => c.input.addEventListener("change", sync));
    const radio = (p: Partition | null, text: string, sub: string) => {
      const input = h("input", { type: "radio", name: "part", onchange: () => { part = p?.index ?? null; } });
      input.checked = p === null;
      return h("label", { class: "list-row" }, input, h("span", {}, text), h("span", { class: "num muted" }, sub));
    };
    const area = h("div", { class: "stack" });
    fill(content, 
      h("div", { class: "row" }, h("h2", {}, h("bdi", {}, name)), h("span", { class: "muted num" }, bytes(info.size))),
      info.warnings.length ? notice("warn", t("Worth knowing"), list(info.warnings)) : null,
      info.partitions.length ? h("fieldset", { class: "list" }, h("legend", {}, t("Where to look")),
        radio(null, t("Everything"), bytes(info.size)),
        ...info.partitions.map((p) => radio(p, [t("Partition {n}", { n: p.index + 1 }), p.name].filter(Boolean).join(": "), [p.fs ?? p.kind, bytes(p.len)].filter(Boolean).join(" · "))))
        : null,
      h("fieldset", {}, h("legend", {}, t("How to look")), undelete.el, existing.el, carve.el),
      h("p", { class: "muted" }, t("On an SSD, deleted files are usually erased by the drive within minutes. A scan may correctly find nothing.")),
      h("div", { class: "actions start" }, go,
        button(t("Copy to an image first"), () => void image()), button(t("Back"), () => void start(), "quiet")),
      area);
    async function scan(): Promise<void> {
      go.disabled = true;
      const s = await runJob(area, api.scan(target, part, undelete.input.checked, carve.input.checked, existing.input.checked && undelete.input.checked));
      sync();
      if (s.session === null) {
        fill(area, notice(s.state === "cancelled" ? "info" : "error", s.state === "cancelled" ? t("Scan cancelled") : t("The scan failed"), s.error?.message));
        return;
      }
      host.setSession(s.session);
      fill(content, 
        h("div", { class: "row" }, h("h2", {}, h("bdi", {}, name)), button(t("New scan"), () => void start(), "quiet")),
        s.warnings.length ? h("details", { class: "notice warn" }, h("summary", {}, t("Limits of this scan")), list(s.warnings)) : null,
        resultsView(s.session));
    }
    async function image(): Promise<void> {
      const out = await api.pickSave(t("Save disk image on a different drive"), "recovery.img");
      if (!out) return;
      const s = await runJob(area, api.createImage(target, out));
      fill(area, s.state === "done"
        ? notice(s.warnings.length ? "warn" : "info", t("The image was saved and verified"), s.warnings.length ? list(s.warnings) : null,
          button(t("Open this image"), () => void inspect({ kind: "image", path: out }, out), "plain"))
        : notice(s.state === "cancelled" ? "info" : "error", s.state === "cancelled" ? t("Copy paused. Choose the same file to continue it.") : t("The image could not be created"), s.error?.message));
    }
  }
  void start();
  return root;
}
