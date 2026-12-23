import { t } from "../i18n";
import { button, h } from "./dom";

export function askPassword(reason: string): Promise<string | null> {
  return new Promise((resolve) => {
    const input = h("input", { type: "password", id: "backup-password", autocomplete: "off", required: true });
    const form = h("form", { method: "dialog" },
      h("h2", { id: "dlg-title" }, t("Backup password")),
      h("p", {}, reason),
      h("label", { for: "backup-password" }, t("Password")), input,
      h("p", { class: "muted" }, t("This is the password chosen when encryption was turned on in iTunes, Finder or Apple Devices. It is not stored.")),
      h("div", { class: "actions" },
        button(t("Cancel"), () => dlg.close()),
        h("button", { type: "submit", class: "btn primary" }, t("Unlock"))));
    const dlg = h("dialog", { "aria-labelledby": "dlg-title" }, form);
    let value: string | null = null;
    form.addEventListener("submit", () => { value = input.value; });
    dlg.addEventListener("close", () => {
      input.value = "";
      dlg.remove();
      resolve(value);
    });
    document.body.append(dlg);
    dlg.showModal();
    input.focus();
  });
}
