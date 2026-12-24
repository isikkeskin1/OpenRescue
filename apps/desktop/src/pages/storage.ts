import { Copy, Disc, FileSearch, HardDrive, HardDriveDownload, Layers, RefreshCw, ScanSearch, Usb, type IconNode } from "lucide";
import { api, errorCode, errorText, type Disk as WholeDisk, type StorageInfo, type Target, type Volume } from "../api";
import { bytes, t } from "../i18n";
import { button, empty, fill, group, h, header, iconButton, limits, list, loading, notice, row, rows, subhead, tile, toggle } from "../ui/dom";
import { confirm } from "../ui/dialog";
import { runJob } from "../ui/job";
import { resultsView } from "../ui/results";
import type { PageHost } from "../main";

const kinds: Record<string, [string, IconNode, string]> = {
  fixed: ["Internal or fixed drive", HardDrive, "blue"], removable: ["Removable drive", Usb, "teal"], optical: ["Optical drive", Disc, "violet"],
};

export function storagePage(host: PageHost): HTMLElement {
  const page = h("div", { class: "page" });
  const step = (...children: Parameters<typeof fill>[1][]) => { fill(page, ...children); page.querySelector("h1")?.focus(); };

  async function pickImage(): Promise<void> {
    const path = await api.pickFile(t("Disk images"), ["img", "dd", "raw", "bin", "iso", "001"]);
    if (path) void inspect({ kind: "image", path }, path);
  }
  async function start(): Promise<void> {
    host.free();
    const content = h("div", { class: "stack" }, loading(t("Looking for drives")));
    fill(page, header(t("Drives and images"), t("Find deleted and lost files. The drive is only read, never changed."),
      iconButton(t("Refresh"), RefreshCw, () => void start()), button(t("Open disk image"), () => void pickImage(), "plain", {}, FileSearch)), content);
    try {
      const [all, disks] = await Promise.all([api.volumes(), api.disks()]);
      const volumes = all.filter((v) => v.kind !== "network");
      fill(content,
        notice("warn", t("Stop using the drive that lost the files."), t("Anything saved to it can overwrite what you want back. Save recovered files to a different drive.")),
        volumes.length ? group(t("Connected drives"), rows(...volumes.map(volume)))
          : empty(HardDrive, t("No drives were found"), t("Connect one, or open a disk image."), button(t("Open disk image"), () => void pickImage(), "primary")),
        disks.length > 0 && group(t("Whole disks"), rows(...disks.map(disk)),
          h("p", { class: "fine" }, t("For lost partitions, and drives that have no letter. Needs administrator rights."))));
    } catch (e) {
      fill(content, notice("error", t("Drives could not be listed"), errorText(e)), button(t("Try again"), () => void start()));
    }
  }
  function volume(v: Volume): HTMLElement {
    const [kind, glyph, tone] = kinds[v.kind] ?? [v.kind, HardDrive, ""];
    const name = v.label ? `${v.label} (${v.root.replace("\\", "")})` : v.root;
    const used = v.total && v.free !== null ? (v.total - v.free) / v.total : 0;
    const usage = v.total ? h("div", { class: "usage" }, h("span", { class: "num" }, t("{free} free of {total}", { free: bytes(v.free), total: bytes(v.total) })),
      h("div", { class: "bar", "aria-hidden": "true" }, h("i", { style: `width:${(used * 100).toFixed(1)}%` }))) : null;
    const el = row(glyph, name, [t(kind), v.filesystem, !v.total && t("Windows cannot read it, but it may still be scanned")].filter(Boolean).join(" · "), usage, tone);
    el.append(button(t("Choose"), () => void inspect({ kind: "volume", root: v.root }, name), "plain", { "aria-label": t("Choose {name}", { name }) }));
    return el;
  }
  function disk(d: WholeDisk): HTMLElement {
    const name = d.model || t("Disk {n}", { n: d.number });
    const facts = [t("Disk {n}", { n: d.number }), d.total ? bytes(d.total) : "", d.letters.length ? d.letters.join(" ") : t("No drive letter")];
    const el = row(Layers, name, facts.filter(Boolean).join(" · "), null, d.letters.length ? "" : "amber");
    el.append(button(t("Choose"), () => void inspect({ kind: "disk", number: d.number }, name), "plain", { "aria-label": t("Choose disk {n}, {name}", { n: d.number, name }) }));
    return el;
  }
  async function inspect(target: Target, name: string): Promise<void> {
    fill(page, subhead(name, "", () => void start()), loading(t("Reading the drive layout")));
    try {
      options(target, name, await api.inspect(target));
    } catch (e) {
      const admin = errorCode(e) === "permission";
      step(subhead(name, "", () => void start()),
        notice("error", admin ? t("Administrator rights are needed") : t("This could not be opened"), errorText(e),
          admin && h("p", {}, t("Close OpenRescue, right-click it and choose Run as administrator. Disk images can be opened without this."))));
    }
  }
  function options(target: Target, name: string, info: StorageInfo): void {
    let part: number | null = null;
    const undelete = toggle("m-undelete", t("Deleted files"), t("Keeps names and folders. Works on FAT, exFAT and NTFS."), true);
    const existing = toggle("m-existing", t("Include files that are not deleted"), t("Useful when the drive no longer opens normally."), false);
    const carve = toggle("m-carve", t("Search by content"), t("Reads everything and recognises files by structure. Slower, and names are lost."), false);
    // A single volume has no space outside its partitions, unless it is damaged.
    const gaps = target.kind !== "volume" || info.partitions.length === 0;
    const lost = toggle("m-lost", t("Look for lost partitions"), t("For a disk that suddenly looks empty. Reads all space outside the known partitions."), info.partitions.length === 0);
    const go = button(t("Start scan"), () => void scan(), "primary", {}, ScanSearch);
    const sync = () => {
      go.disabled = !undelete.input.checked && !carve.input.checked;
      existing.input.disabled = !undelete.input.checked;
      lost.input.disabled = !undelete.input.checked || part !== null;
    };
    [undelete, carve].forEach((c) => c.input.addEventListener("change", sync));
    const radio = (index: number | null, glyph: IconNode, title: string, sub: string) => {
      const input = h("input", { type: "radio", name: "part", onchange: () => { part = index; sync(); } });
      input.checked = index === null;
      return h("label", { class: "row" }, tile(glyph), h("span", { class: "row-text" }, h("strong", {}, h("bdi", {}, title)), h("span", { class: "num" }, sub)), input);
    };
    const back = () => options(target, name, info);
    const refused = h("div", {});
    step(subhead(name, bytes(info.size), () => void start()),
      info.warnings.length > 0 && notice("warn", t("Worth knowing"), list(info.warnings)),
      h("div", { class: "split" },
        group(t("How to look"), undelete.el, existing.el, gaps && lost.el, carve.el),
        info.partitions.length > 0 && h("div", { role: "radiogroup", "aria-label": t("Where to look") }, group(t("Where to look"), radio(null, Layers, t("Everything"), bytes(info.size)),
          ...info.partitions.map((p) => radio(p.index, HardDrive, [p.index ? t("Partition {n}", { n: p.index }) : t("Whole volume"), p.name].filter(Boolean).join(": "), [p.fs ?? p.kind, bytes(p.len)].filter(Boolean).join(" · ")))))),
      h("div", { class: "actions" }, go, button(t("Copy to an image first"), () => void image(), "plain", {}, Copy)),
      refused,
      h("p", { class: "fine" }, t("On an SSD, deleted files are usually erased by the drive within minutes. A scan may correctly find nothing.")));

    async function scan(): Promise<void> {
      const area = h("div", { class: "center" });
      step(subhead(name, t("The drive is only being read"), back), area);
      const s = await runJob(area, api.scan(target, part, undelete.input.checked, carve.input.checked, existing.input.checked && undelete.input.checked, gaps && lost.input.checked && !lost.input.disabled));
      // The user may have gone back while the scan was running.
      if (!area.isConnected) {
        if (s.session !== null) void api.closeSession(s.session);
        return;
      }
      if (s.session === null) {
        fill(area, notice(s.state === "cancelled" ? "info" : "error", s.state === "cancelled" ? t("Scan cancelled") : t("The scan failed"), s.error?.message));
        return;
      }
      host.keep(s.session);
      step(subhead(name, "", () => { host.free(); back(); }), s.problems.length > 0 && notice("warn", t("Not everything could be read"), list(s.problems)),
        limits(t("Limits of this scan"), s.warnings), resultsView(s.session));
    }
    async function image(): Promise<void> {
      const out = await api.pickSave(t("Save disk image on a different drive"), "recovery.img");
      if (!out) return;
      try {
        const note = await api.checkSaving(null, target, out);
        if (note && !(await confirm(t("Save here anyway?"), note, t("Save here"), t("Choose another place")))) return void image();
      } catch (e) {
        refused.replaceChildren(notice("error", t("The image cannot be saved there"), errorText(e)));
        return;
      }
      const area = h("div", { class: "center" });
      step(subhead(name, t("Copying to an image"), back), area);
      const s = await runJob(area, api.createImage(target, out));
      fill(area, s.state === "done"
        ? empty(HardDriveDownload, s.problems.length ? t("The image was saved, but some areas could not be read") : t("The image was saved and verified"), s.problems.length ? list(s.problems) : t("Scan the image, and leave the original drive alone."),
          button(t("Open this image"), () => void inspect({ kind: "image", path: out }, out), "primary"))
        : notice(s.state === "cancelled" ? "info" : "error", s.state === "cancelled" ? t("Copy paused. Choose the same file to continue it.") : t("The image could not be created"), s.error?.message));
    }
  }
  void start();
  return page;
}
