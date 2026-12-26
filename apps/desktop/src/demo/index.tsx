import type { Locale } from "../i18n/runtime";
import { installDemoApi } from "./api";

installDemoApi();

const supportedLocales = new Set<Locale>(["zh-CN", "en-US", "pt-BR"]);
const params = new URLSearchParams(window.location.search);
const requestedLocale = params.get("locale");
const locale: Locale = requestedLocale && supportedLocales.has(requestedLocale as Locale)
  ? (requestedLocale as Locale)
  : "zh-CN";
const theme = params.get("theme") === "default-light" ? "default-light" : "default-dark";

document.documentElement.dataset.platform = "macos";
localStorage.setItem("cursor-byok.locale", locale);
localStorage.setItem("cursor-byok.theme", theme);

void import("../index");
