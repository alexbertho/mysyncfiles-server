"use strict";
// Runs before the first paint. Applied by the deferred scripts, the theme would
// first show a light page on every load.
{
  let saved;
  try { saved = localStorage.getItem("mysync-theme"); } catch (_) {}
  const dark = saved ? saved === "dark" : matchMedia("(prefers-color-scheme: dark)").matches;
  document.documentElement.dataset.theme = dark ? "dark" : "light";
}
