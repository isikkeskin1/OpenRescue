import { api } from "../api";
import { t } from "../i18n";
import { button, fill, h, header, list, notice } from "../ui/dom";
import { runJob } from "../ui/job";
import { resultsView } from "../ui/results";
import type { PageHost } from "../main";

export function databasePage(host: PageHost): HTMLElement {
  const content = h("div", { class: "stack" });
  const intro = () => {
    host.setSession(null);
    fill(content, h("div", { class: "empty" },
      h("h2", {}, t("Recover rows from a SQLite database")),
      h("p", {}, t("Many apps keep messages, notes and history in SQLite files. Deleted rows can remain in unused space until the database is compacted. If a file ending in -wal sits next to the database, it is read too.")),
      button(t("Open database"), () => void pick(), "primary")));
  };
  async function pick(): Promise<void> {
    const path = await api.pickFile(t("SQLite databases"), ["db", "sqlite", "sqlite3", "sqlitedb", "storedata"]);
    if (!path) return;
    const s = await runJob(content, api.openDatabase(path));
    if (s.session === null) {
      fill(content, notice(s.state === "cancelled" ? "info" : "error", s.state === "cancelled" ? t("Reading was cancelled") : t("This database could not be read"), s.error?.message), button(t("Back"), intro));
      return;
    }
    host.setSession(s.session);
    fill(content, h("div", { class: "row" }, h("h2", {}, h("bdi", {}, path.split(/[\\/]/).pop() ?? path)), button(t("Close database"), intro, "quiet")),
      ...(s.warnings.length ? [h("details", { class: "notice warn" }, h("summary", {}, t("About this database")), list(s.warnings))] : []),
      resultsView(s.session, { exportTitle: t("Save selected as a table") }));
  }
  intro();
  return h("div", { class: "page" }, header(t("Databases"), t("Read damaged SQLite files and look for deleted rows. The file is not changed.")), content);
}
