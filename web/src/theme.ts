import { resolvedLocale } from "./i18n";

export const palettes = {
  light: { surface: "#ffffff", text: "#202124", muted: "#60656c", border: "#dadddf", edge: "#858a91", accent: "#2257b5", tint: "#edf3ff", warning: "#805700", ok: "#265b19" },
  dark: { surface: "#191b1e", text: "#f1f2f3", muted: "#aeb4be", border: "#3c4149", edge: "#7a828e", accent: "#a8c6ff", tint: "#24334e", warning: "#f3ce7b", ok: "#7ab948" },
};
/** Apply what the host says about itself: language, light or dark, its style variables, and the area that is safe to use. */
export function theme(context: any = {}) {
  const root = document.documentElement;
  root.lang = resolvedLocale(context.locale);
  const mode = context.theme ?? (globalThis.matchMedia?.("(prefers-color-scheme: dark)").matches ? "dark" : "light");
  root.setAttribute("data-theme", mode);
  root.style.colorScheme = mode;
  for (const [k, v] of Object.entries(palettes[mode === "dark" ? "dark" : "light"])) root.style.setProperty(`--fallback-${k}`, v);
  for (const [name, value] of Object.entries(context.styles?.variables ?? {}))
    if (name.startsWith("--") && typeof value === "string") root.style.setProperty(name, value);
  for (const side of ["top", "right", "bottom", "left"] as const)
    root.style.setProperty(`--safe-${side}`, `${Number(context.safeAreaInsets?.[side]) || 0}px`);
}
