// *Send feedback…*: the email the web UI opens, word for word what src/feedback.rs
// writes for `myground feedback` (both tests pin the same text). Only the app,
// the browser and system, and the language go in: never the server's address,
// tailnet, apps, backups, keys or anything about the account.

declare const __APP_VERSION__: string;

export const SUPPORT = "support@borodutch.com";

export interface About {
  platform: string;
  version?: string;
  os?: string;
  device?: string;
  language?: string;
}

export function feedbackMail({ platform, version = "", os = "", device = "", language = "" }: About) {
  const v = version && ` ${version}`;
  const subject = `MyGround feedback (${platform}${v})`;
  const details = ([["App", `MyGround ${platform}${v}`], ["System", os], ["Device", device], ["Language", language]] as const)
    .filter(([, x]) => x)
    .map(([k, x]) => `${k}: ${x}\n`)
    .join("");
  const body = `\n\n--\n${details}`;
  // As Rust encodes: encodeURIComponent leaves !'()* alone.
  const enc = (s: string) => encodeURIComponent(s).replace(/[!'()*]/g, (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`);
  const url = `mailto:${SUPPORT}?subject=${enc(subject)}&body=${enc(body.replace(/\n/g, "\r\n"))}`;
  return { subject, body, url, text: `To: ${SUPPORT}\nSubject: ${subject}\n\n${details}` };
}

/** This browser and system, e.g. "Chrome 131 on macOS". */
export function browserName(ua = navigator.userAgent) {
  const b = ([["Edge", /Edg\/(\d+)/], ["Opera", /OPR\/(\d+)/], ["Firefox", /(?:Firefox|FxiOS)\/(\d+)/], ["Chrome", /(?:Chrome|CriOS)\/(\d+)/], ["Safari", /Version\/(\d+)[.\d]* .*Safari/]] as const)
    .map(([n, r]) => [n, ua.match(r)] as const)
    .find(([, m]) => m);
  const os = ([["Android", /Android/], ["iOS", /iPhone|iPad/], ["ChromeOS", /CrOS/], ["macOS", /Mac OS X/], ["Windows", /Windows/], ["Linux", /Linux/]] as const).find(([, r]) => r.test(ua));
  return [b && `${b[0]} ${b[1]![1]}`, os?.[0]].filter(Boolean).join(" on ");
}

/** Copies plain text; navigator.clipboard is missing on plain-HTTP pages (http://<lan-ip>:8080), so fall back to execCommand. */
async function copy(text: string) {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    // select() takes the focus; it goes back afterwards, so the toast after Copy still knows the keyboard was in it.
    const was = document.activeElement;
    const t = Object.assign(document.createElement("textarea"), { value: text });
    t.style.cssText = "position:fixed;opacity:0";
    document.body.append(t);
    t.select();
    const ok = document.execCommand("copy");
    t.remove();
    if (was instanceof HTMLElement) was.focus({ preventScroll: true });
    return ok;
  }
}

/** Where the keyboard was when the first toast opened, to go back to when one closes with the focus in it. */
let back: Element | null = null;

/** A toast at the foot of the page, with a close button (or Escape); a newer one replaces it. It stays while the pointer
 *  or focus is on it, else goes after 10 s. It takes the focus only from the toast it replaces (after Copy). */
function toast(text: string, action?: { label: string; run: () => void }) {
  const old = document.getElementById("feedback-toast");
  const keep = !!old?.contains(document.activeElement);
  if (!keep) back = document.activeElement;
  old?.remove();
  const box = Object.assign(document.createElement("div"), {
    id: "feedback-toast",
    role: "status",
    // Clear of the sidebar on a phone, centred on wider screens.
    className: "fixed bottom-4 left-18 right-4 sm:left-1/2 sm:right-auto sm:-translate-x-1/2 sm:w-full z-50 max-w-md flex items-center gap-3 px-4 py-3 bg-gray-800 border border-gray-700 rounded-lg shadow-lg text-sm text-gray-200",
  });
  const message = Object.assign(document.createElement("span"), { className: "flex-1 select-text" });
  const button = (label: string, run: () => void, extra = "") => {
    const b = Object.assign(document.createElement("button"), { type: "button", className: `px-3 py-1 hover:bg-gray-600 rounded text-gray-100 shrink-0 ${extra}`, textContent: label });
    b.onclick = run;
    return b;
  };
  const act = action && button(action.label, action.run, "bg-gray-700");
  const dismiss = () => {
    const had = box.contains(document.activeElement);
    box.remove();
    if (had && back instanceof HTMLElement && back.isConnected) back.focus({ preventScroll: true });
  };
  const close = Object.assign(button("×", dismiss, "text-gray-400"), { title: "Close", ariaLabel: "Close" });
  box.append(message, ...(act ? [act] : []), close);
  document.body.append(box);
  // Filled in once the live region is in the page, so screen readers announce it.
  requestAnimationFrame(() => (message.textContent = text));
  if (keep) (act ?? close).focus({ preventScroll: true });
  box.addEventListener("keydown", (e) => e.key === "Escape" && dismiss());
  let timer = 0;
  const later = () => (timer = window.setTimeout(() => box.isConnected && !box.matches(":hover, :focus-within") && box.remove(), 10000));
  later();
  const restart = () => (clearTimeout(timer), later());
  box.addEventListener("mouseleave", restart);
  box.addEventListener("focusout", restart);
}

/** Opens the feedback email. A page can't tell whether a mail app took the link, so a toast always offers the address and details to copy. */
export function sendFeedback() {
  const f = feedbackMail({ platform: "Web", version: __APP_VERSION__, os: browserName(), language: navigator.language });
  // A new tab, so a web mail handler (Gmail) never replaces this page and the setup in progress on it; no referrer, so
  // that handler never learns the server's address.
  window.open(f.url, "_blank", "noopener,noreferrer");
  toast("No email opened? Copy the address and details, then paste them into an email.", {
    label: "Copy",
    run: () => copy(f.text).then((ok) => toast(ok ? `Copied. Send them to ${SUPPORT}.` : `Write to ${SUPPORT}.`)),
  });
}
