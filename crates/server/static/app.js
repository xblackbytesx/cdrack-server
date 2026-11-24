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

// Likes (phase 3 step 2): any heart posts the change; every heart for the
// same track or album on the page (and in the player) follows.
document.addEventListener("click", async (ev) => {
  const b = ev.target instanceof Element ? ev.target.closest("[data-like-track], [data-like-album]") : null;
  if (!b) return;
  ev.preventDefault();
  const kind = b.hasAttribute("data-like-album") ? "album" : "track";
  const id = parseInt(kind === "album" ? b.dataset.likeAlbum : b.dataset.likeTrack, 10);
  if (!id) return;
  const liked = b.getAttribute("aria-pressed") !== "true";
  try {
    const r = await fetch("/api/likes", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ [kind]: id, liked }),
      credentials: "same-origin",
    });
    if (!r.ok) return;
    for (const el of document.querySelectorAll(`[data-like-${kind}="${id}"]`)) {
      el.setAttribute("aria-pressed", liked ? "true" : "false");
    }
  } catch (_) {
    /* offline: the heart stays as it was */
  }
});

// "Add to playlist" (phase 3 step 3): one dialog for every add button. It
// lists the playlists the account may add to, adds to one, or makes a new
// one and adds to it.
const atp = document.getElementById("add-to-playlist");
let atpTracks = [];

async function postJson(url, body) {
  const r = await fetch(url, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
    credentials: "same-origin",
  });
  const data = await r.json().catch(() => ({}));
  if (!r.ok) throw new Error(data.error || "Something went wrong.");
  return data;
}

function atpStatus(text) {
  atp.querySelector(".atp-status").textContent = text;
}

function atpDone(name, added) {
  atpStatus(added === 1 ? `Added to ${name}.` : `Added ${added} songs to ${name}.`);
  setTimeout(() => atp.open && atp.close(), 1200);
}

async function openAtp(ids, what) {
  atpTracks = ids;
  atp.querySelector(".atp-what").textContent = what ? `Adding ${what}.` : "";
  atpStatus("");
  atp.querySelector("input[name=atp-name]").value = "";
  const list = atp.querySelector(".atp-list");
  list.replaceChildren();
  atp.showModal();
  try {
    const r = await fetch("/api/playlists", { credentials: "same-origin" });
    const lists = await r.json();
    for (const p of lists) {
      const li = document.createElement("li");
      const b = document.createElement("button");
      b.type = "button";
      b.className = "atp-target";
      b.dataset.atpTarget = String(p.id);
      b.textContent = p.mine ? p.name : `${p.name} (${p.owner})`;
      li.append(b);
      list.append(li);
    }
  } catch (_) {
    atpStatus("Your playlists could not be loaded.");
  }
}

if (atp) {
  document.addEventListener("click", async (ev) => {
    const t = ev.target instanceof Element ? ev.target : null;
    if (!t) return;
    const open = t.closest("[data-add-to-playlist]");
    if (open && open.dataset.addToPlaylist) {
      ev.preventDefault();
      const ids = open.dataset.addToPlaylist.split(",").map((x) => parseInt(x, 10)).filter(Boolean);
      return openAtp(ids, open.dataset.what || "");
    }
    const target = t.closest("[data-atp-target]");
    if (target) {
      try {
        const r = await postJson(`/api/playlists/${target.dataset.atpTarget}/tracks`, { tracks: atpTracks });
        atpDone(target.textContent, r.added);
      } catch (e) {
        atpStatus(e.message);
      }
      return;
    }
    if (t.closest("[data-atp-create]")) {
      const name = atp.querySelector("input[name=atp-name]").value.trim();
      if (!name) return atpStatus("Give the new playlist a name.");
      try {
        const r = await postJson("/api/playlists", { name, tracks: atpTracks });
        atpDone(name, r.added);
      } catch (e) {
        atpStatus(e.message);
      }
    }
  });
}

// Reordering a playlist by dragging a row's handle; the up and down buttons
// do the same without dragging (and on touch screens).
let dragRow = null;
document.addEventListener("dragstart", (ev) => {
  const handle = ev.target instanceof Element ? ev.target.closest(".drag-handle") : null;
  dragRow = handle ? handle.closest(".playlist-entry") : null;
  if (!dragRow) return;
  dragRow.dataset.dragging = "";
  ev.dataTransfer.effectAllowed = "move";
  ev.dataTransfer.setData("text/plain", dragRow.dataset.entry);
});
document.addEventListener("dragover", (ev) => {
  const row = dragRow && ev.target instanceof Element ? ev.target.closest(".playlist-entry") : null;
  if (!row || row === dragRow) return;
  ev.preventDefault();
  for (const r of document.querySelectorAll(".playlist-entry[data-drop]")) delete r.dataset.drop;
  row.dataset.drop = "";
});
document.addEventListener("dragend", () => {
  if (dragRow) delete dragRow.dataset.dragging;
  for (const r of document.querySelectorAll(".playlist-entry[data-drop]")) delete r.dataset.drop;
  dragRow = null;
});
document.addEventListener("drop", async (ev) => {
  const row = dragRow && ev.target instanceof Element ? ev.target.closest(".playlist-entry") : null;
  if (!row || row === dragRow) return;
  ev.preventDefault();
  const list = row.closest("[data-playlist]");
  const r = await fetch(`/playlists/${list.dataset.playlist}/entries/${dragRow.dataset.entry}/move`, {
    method: "POST",
    headers: { "content-type": "application/x-www-form-urlencoded", "x-cdrack-drag": "1" },
    body: `to=${encodeURIComponent(row.dataset.entry)}`,
    credentials: "same-origin",
  });
  // The page again, with numbers and play order right.
  if (r.ok && window.htmx) {
    window.htmx.ajax("GET", location.pathname, { target: "#main", select: "#main", swap: "outerHTML" });
  }
});

// Wrapped (phase 5 step 2, decision 77): the cards one at a time, full
// screen. Without this (or at ?all) they stay a plain page. Tap the left
// third or the right, swipe, arrow keys or space; Escape or the close
// button leaves to the plain page in place. The shell behind is inert.
// Figures count up unless reduced motion is asked for.
let story = null;
const reducedMotion = () => matchMedia("(prefers-reduced-motion: reduce)").matches;
const numberText = (n) => n.toLocaleString("en-US");

function countUp(card) {
  for (const el of card.querySelectorAll("[data-count]")) {
    const to = parseInt(el.dataset.count, 10);
    if (!(to > 0) || reducedMotion()) continue;
    const start = performance.now();
    const frame = (now) => {
      const p = Math.min(1, (now - start) / 900);
      el.textContent = numberText(Math.round(to * (1 - Math.pow(1 - p, 3))));
      if (p < 1 && story) requestAnimationFrame(frame);
      else el.textContent = numberText(to);
    };
    el.textContent = "0";
    requestAnimationFrame(frame);
  }
}

function showCard(n, dir) {
  if (!story) return;
  const { cards, progress, prev, next } = story;
  n = Math.max(0, Math.min(cards.length - 1, n));
  cards.forEach((c, k) => {
    c.hidden = k !== n;
    c.classList.remove("is-entering", "is-entering-back");
  });
  const card = cards[n];
  if (dir && !reducedMotion()) card.classList.add(dir > 0 ? "is-entering" : "is-entering-back");
  [...progress.children].forEach((li, k) => li.toggleAttribute("data-seen", k <= n));
  prev.disabled = n === 0;
  next.disabled = n === cards.length - 1;
  story.i = n;
  countUp(card);
  const title = card.querySelector(".wrapped-title");
  if (title) title.focus({ preventScroll: true });
}

function startStory() {
  const root = document.querySelector(".wrapped[data-story]");
  if (!root || root.classList.contains("is-story")) return;
  const cards = [...root.querySelectorAll(":scope > .wrapped-card")];
  if (!cards.length) return;
  const progress = root.querySelector(".wrapped-progress");
  const prev = root.querySelector('[data-story-step="-1"]');
  const next = root.querySelector('[data-story-step="1"]');
  progress.replaceChildren(...cards.map(() => document.createElement("li")));
  cards.forEach((c, k) => {
    c.setAttribute("aria-roledescription", "card");
    c.setAttribute("aria-label", `${k + 1} of ${cards.length}`);
  });
  for (const el of root.querySelectorAll("[data-story-chrome]")) el.hidden = false;
  const behind = [...document.querySelectorAll(".app-shell > :not(main)")];
  for (const el of behind) el.inert = true;
  root.classList.add("is-story");
  root.setAttribute("role", "region");
  root.setAttribute("aria-roledescription", "story");
  root.setAttribute("aria-label", document.title);
  document.documentElement.dataset.storyOpen = "";
  story = { root, cards, progress, prev, next, behind, i: 0, swipe: null, swallow: false };
  showCard(0, 0);
}

function leaveStory() {
  if (!story) return;
  const { root, cards, behind } = story;
  story = null;
  root.classList.remove("is-story");
  for (const attr of ["role", "aria-roledescription", "aria-label"]) root.removeAttribute(attr);
  for (const c of cards) {
    c.hidden = false;
    c.classList.remove("is-entering", "is-entering-back");
    c.removeAttribute("aria-roledescription");
    c.removeAttribute("aria-label");
  }
  for (const el of root.querySelectorAll("[data-count]")) el.textContent = numberText(parseInt(el.dataset.count, 10) || 0);
  for (const el of root.querySelectorAll("[data-story-chrome]")) el.hidden = true;
  // The header now offers the story again instead of the plain page.
  for (const el of root.querySelectorAll(".wrapped-head [data-story-leave], [data-story-leave-group]")) el.hidden = true;
  for (const el of root.querySelectorAll("[data-story-replay]")) el.hidden = false;
  for (const el of behind) el.inert = false;
  delete document.documentElement.dataset.storyOpen;
  root.removeAttribute("data-story");
  history.replaceState(history.state, "", root.dataset.plainHref);
  const head = root.querySelector(".wrapped-head h1");
  if (head) {
    head.tabIndex = -1;
    head.focus();
  }
}

/** After any swap: start a story the page asks for; let go of one that left. */
function syncStory() {
  if (story && !document.contains(story.root)) {
    for (const el of story.behind) el.inert = false;
    story = null;
  }
  if (!story) delete document.documentElement.dataset.storyOpen;
  startStory();
}

document.addEventListener("click", (ev) => {
  if (!story) return;
  const t = ev.target instanceof Element ? ev.target : null;
  if (!t || !story.root.contains(t)) return;
  if (story.swallow) {
    story.swallow = false;
    return;
  }
  if (t.closest("[data-story-leave]")) {
    ev.preventDefault();
    return leaveStory();
  }
  const step = t.closest("[data-story-step]");
  if (step) return showCard(story.i + parseInt(step.dataset.storyStep, 10), parseInt(step.dataset.storyStep, 10));
  if (t.closest("a, button, summary, details, input, select, textarea, label, form")) return;
  const back = ev.clientX < window.innerWidth / 3;
  showCard(story.i + (back ? -1 : 1), back ? -1 : 1);
});

document.addEventListener("pointerdown", (ev) => {
  if (story && story.root.contains(ev.target)) story.swipe = { x: ev.clientX, y: ev.clientY };
});
document.addEventListener("pointerup", (ev) => {
  if (!story || !story.swipe) return;
  const dx = ev.clientX - story.swipe.x;
  const dy = ev.clientY - story.swipe.y;
  story.swipe = null;
  if (Math.abs(dx) > 50 && Math.abs(dx) > Math.abs(dy) * 1.5) {
    story.swallow = true;
    showCard(story.i + (dx < 0 ? 1 : -1), dx < 0 ? 1 : -1);
  }
});

document.addEventListener("keydown", (ev) => {
  if (!story || ev.altKey || ev.ctrlKey || ev.metaKey) return;
  const t = ev.target instanceof Element ? ev.target : null;
  if (t && t.closest("input, select, textarea")) return;
  if (ev.key === "Escape") {
    ev.preventDefault();
    return leaveStory();
  }
  // Space on a focused button or link presses it instead.
  if (ev.key === " " && t && t.closest("a, button, summary")) return;
  const forward = ev.key === "ArrowRight" || ev.key === " " || ev.key === "PageDown";
  const back = ev.key === "ArrowLeft" || ev.key === "PageUp";
  if (forward || back) {
    ev.preventDefault();
    showCard(story.i + (forward ? 1 : -1), forward ? 1 : -1);
  }
});

syncPage();
syncSelecting();
syncStory();
document.addEventListener("htmx:afterSettle", syncPage);
document.addEventListener("htmx:afterSettle", syncSelecting);
document.addEventListener("htmx:afterSettle", syncStory);
document.addEventListener("htmx:historyRestore", syncStory);
document.addEventListener("htmx:historyRestore", syncPage);
