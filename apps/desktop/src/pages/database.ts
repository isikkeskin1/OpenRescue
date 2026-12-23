import { Database } from "lucide";
import { api } from "../api";
import { t } from "../i18n";
import { button, empty, fill, h, header, limits, notice, subhead } from "../ui/dom";
import { runJob } from "../ui/job";
import { resultsView } from "../ui/results";
import type { PageHost } from "../main";

export function databasePage(host: PageHost): HTMLElement {
  const page = h("div", { class: "page" });
  function start(): void {
    host.setSession(null);
    fill(page, header(t("Databases"), t("Read damaged SQLite files and look for deleted rows. The file is not changed.")),
      empty(Database, t("Recover rows from a SQLite database"),
        t("Many apps keep messages, notes and history in SQLite files. Deleted rows can remain until the database is compacted. A matching -wal file is read too."),
        button(t("Open database"), () => void pick(), "primary")));
  }
  async function pick(): Promise<void> {
    const path = await api.pickFile(t("SQLite databases"), ["db", "sqlite", "sqlite3", "sqlitedb", "storedata"]);
    if (!path) return;
    const name = path.split(/[\\/]/).pop() ?? path;
    const area = h("div", { class: "center" });
    fill(page, subhead(name, t("Reading the database"), start), area);
    const s = await runJob(area, api.openDatabase(path));
    if (!area.isConnected) {
      if (s.session !== null) void api.closeSession(s.session);
      return;
    }
    if (s.session === null) {
      fill(area, notice(s.state === "cancelled" ? "info" : "error", s.state === "cancelled" ? t("Reading was cancelled") : t("This database could not be read"), s.error?.message));
      return;
    }
    host.setSession(s.session);
    fill(page, subhead(name, "", start), limits(t("About this database"), s.warnings), resultsView(s.session, { exportTitle: t("Save as a table") }));
  }
  start();
  return page;
}
