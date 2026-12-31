// Interface language: each text is written in both languages where it is used.
// index.html holds the English text, and the French one in `data-fr*` attributes.

export type Lang = "en" | "fr";

let lang: Lang = navigator.language.toLowerCase().startsWith("fr") ? "fr" : "en";

export const t = (en: string, fr: string): string => (lang === "fr" ? fr : en);

/** Plural mark of a word, the same in both languages. */
export const s = (n: number): string => (n > 1 ? "s" : "");

export function setLang(next: Lang) {
  lang = next;
  document.documentElement.lang = next;
  translate("fr", (el) => el.textContent, (el, text) => (el.textContent = text));
  for (const attr of ["title", "placeholder"]) {
    translate(`fr-${attr}`, (el) => el.getAttribute(attr), (el, text) => el.setAttribute(attr, text));
  }
}

/** Swaps the texts of the elements that carry `data-<name>`, keeping the English one aside. */
function translate(name: string, get: (el: HTMLElement) => string | null, set: (el: HTMLElement, text: string) => void) {
  const english = `data-en-${name}`;
  for (const el of document.querySelectorAll<HTMLElement>(`[data-${name}]`)) {
    if (!el.hasAttribute(english)) el.setAttribute(english, get(el) ?? "");
    set(el, el.getAttribute(lang === "fr" ? `data-${name}` : english)!);
  }
}

setLang(lang);
