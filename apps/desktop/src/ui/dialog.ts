import { LockKeyhole, TriangleAlert } from "lucide";
import { t } from "../i18n";
import { button, h, tile } from "./dom";

/** True only when the first button is chosen. Escape and the second button mean no. */
export function confirm(title: string, body: string, yes: string, no: string): Promise<boolean> {
  return new Promise((resolve) => {
    let answer = false;
    const stay = button(no, () => dlg.close(), "primary");
    const dlg = h("dialog", { "aria-labelledby": "ask-title", "aria-describedby": "ask-body" },
      h("form", { method: "dialog" }, tile(TriangleAlert, "amber large"), h("h2", { id: "ask-title" }, title), h("p", { id: "ask-body" }, body),
        h("div", { class: "actions" }, button(yes, () => { answer = true; dlg.close(); }), stay)));
    dlg.addEventListener("close", () => { dlg.remove(); resolve(answer); });
    document.body.append(dlg);
    dlg.showModal();
    stay.focus();
  });
}

export function askPassword(reason: string): Promise<string | null> {
  return new Promise((resolve) => {
    const input = h("input", { type: "password", id: "backup-password", autocomplete: "off", required: true });
    const form = h("form", { method: "dialog" }, tile(LockKeyhole, "accent large"),
      h("h2", { id: "dlg-title" }, t("Unlock this backup")), h("p", {}, reason),
      h("label", { for: "backup-password", class: "sr" }, t("Backup password")), input,
      h("p", { class: "fine" }, t("This is the password chosen when encryption was turned on in iTunes, Finder or Apple Devices. It is not stored.")),
      h("div", { class: "actions" }, button(t("Cancel"), () => dlg.close()), h("button", { type: "submit", class: "btn primary" }, t("Unlock"))));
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
