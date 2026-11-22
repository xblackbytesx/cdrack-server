// CDRack shell (decisions 19 and 25). Keeps the page accent and the active
// navigation in step with boosted navigation. The player island (the MSE
// engine of decision 24) joins in step 8.
//
// The CSP forbids inline styles in markup, so accents travel as
// data-accent attributes and are applied here through the CSSOM.

const HEX = /^#[0-9a-f]{6}$/i;

function setAccent(el, value) {
  if (value && HEX.test(value)) el.style.setProperty("--accent-source", value);
  else el.style.removeProperty("--accent-source");
}

/** Every element with data-accent (cards, samples) gets its own accent. */
function applyAccents(root) {
  for (const el of root.querySelectorAll("[data-accent]")) setAccent(el, el.dataset.accent);
}

/** The page's accent tints the whole shell, the player included. */
function syncPage() {
  const main = document.getElementById("main");
  setAccent(document.documentElement, main && main.dataset.accent);
  if (main) applyAccents(main);

  // The navigation lives outside the swapped region: in each nav, mark the
  // link that matches the location best.
  const path = location.pathname;
  const hits = (href) => (href === "/" ? path === "/" : path === href || path.startsWith(href + "/"));
  for (const nav of document.querySelectorAll("nav")) {
    const links = [...nav.querySelectorAll(".nav-link[href]")];
    const best = Math.max(0, ...links.map((a) => a.getAttribute("href")).filter(hits).map((h) => h.length));
    for (const a of links) {
      const href = a.getAttribute("href");
      if (best > 0 && hits(href) && href.length === best) a.setAttribute("aria-current", "page");
      else a.removeAttribute("aria-current");
    }
  }
}

// Select mode (the owner's editor, phase 2): the row checkboxes show only
// while it is on. The Select toggle switches it for this tab; without a
// choice it is on while tracks are selected.
const SELECT_KEY = "cdrack.selecting";
function selecting() {
  const chosen = sessionStorage.getItem(SELECT_KEY);
  if (chosen) return chosen === "on";
  const bar = document.getElementById("selection-bar");
  return !!bar && !bar.hidden;
}
function syncSelecting() {
  const main = document.getElementById("main");
  if (!main) return;
  const on = selecting();
  main.toggleAttribute("data-selecting", on);
  for (const b of document.querySelectorAll("[data-select-toggle]")) b.setAttribute("aria-pressed", on ? "true" : "false");
}
document.addEventListener("click", (ev) => {
  const t = ev.target instanceof Element ? ev.target.closest("[data-select-toggle]") : null;
  if (!t) return;
  sessionStorage.setItem(SELECT_KEY, selecting() ? "off" : "on");
  syncSelecting();
});

syncPage();
syncSelecting();
document.addEventListener("htmx:afterSettle", syncPage);
document.addEventListener("htmx:afterSettle", syncSelecting);
document.addEventListener("htmx:historyRestore", syncPage);
