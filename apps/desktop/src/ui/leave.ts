import { t } from "../i18n";
import { confirm } from "./dialog";

/** Work that ends when its page is left. Each entry stops one job. */
const running = new Set<() => void>();

/** Registers a running job. Call the result once it has ended. */
export function working(stop: () => void): () => void {
  running.add(stop);
  return () => running.delete(stop);
}
/** Goes on at once when nothing runs. Otherwise asks before stopping the work. */
export function leaving(next: () => void): void {
  if (!running.size) return next();
  void confirm(t("Stop what is running?"), t("Leaving this page stops the current task. Files already saved are kept."), t("Stop and leave"), t("Keep going")).then((yes) => {
    if (!yes) return;
    running.forEach((stop) => stop());
    next();
  });
}
