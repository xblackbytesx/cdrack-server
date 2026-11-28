// CDRack player island (decisions 19, 24 and 25; phase 1 step 8).
//
// Lives outside the swapped #main region, so boosted navigation never
// interrupts it. Two engines:
//  - MSE (quality "original", where the browser takes FLAC in MP4): one
//    <audio>, one SourceBuffer, every track appended at the end of the
//    previous one with an append window cut to its exact sample count, so
//    tracks follow each other without a gap. Tracks stream in as they
//    download; at most ~45 s are kept ahead and played audio is removed
//    (Chrome caps an audio SourceBuffer at about 12 MB).
//  - Elements (Opus or MP3 quality, or no FLAC in MSE): two <audio>
//    elements taking turns; not gapless, as the settings say.
// No inline script, no eval; the CSP stays strict.

const bar = document.getElementById("player");
if (bar) start(bar);

function start(bar) {
  const MSE_TYPE = 'audio/mp4; codecs="flac"';
  const AHEAD = 45; // seconds buffered ahead at most
  const AHEAD_BYTES = 8 * 1024 * 1024; // and at most this much (hi-res FLAC)
  const BEHIND = 15; // seconds kept behind the playhead
  // Appends go in slices: a browser may hand over a whole track in one
  // chunk (Firefox after a pause), and one append larger than the
  // SourceBuffer's quota would never fit, stalling playback at the end of
  // what was buffered.
  const SLICE = 512 * 1024;
  const quality = bar.dataset.quality || "original";
  const rgMode = bar.dataset.replayGain || "off";
  const storeKey = "cdrack.player." + (bar.dataset.user || "0");
  const useMse =
    quality === "original" && typeof MediaSource !== "undefined" && MediaSource.isTypeSupported(MSE_TYPE);

  const panel = document.getElementById("now-playing");
  // Lyrics in the now-playing panel (phase 2 step 7).
  const ly = {
    view: localStorage.getItem("cdrack.panelView") === "lyrics" ? "lyrics" : "queue",
    cache: new Map(), // track id -> { source, synced, lines, editable, lookup }
    message: null, // { id, text }: what the last lookup said
    shownFor: undefined, // the track id whose lyrics are rendered
    lines: [], // synced lines: [{ ms, el }]
    current: -2,
    userScrolled: 0, // when the listener last scrolled the panel
  };
  const $ = (sel, root = bar) => root.querySelector(sel);
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

  // ------------------------------------------------------------------ queue
  const host = {
    queue: [], // items in play order
    original: null, // the order before shuffling
    index: -1,
    repeat: "off", // off | all | one
    volume: 0.8,
    muted: false,
    error: null,
    get current() {
      return this.queue[this.index] || null;
    },
    /** The item to play after position i, as the queue stands now. */
    nextFrom(i, manual = false) {
      if (this.repeat === "one" && !manual) return i;
      if (i + 1 < this.queue.length) return i + 1;
      if (this.repeat === "all" && this.queue.length) return 0;
      return null;
    },
  };

  /** Seconds a track lasts, exactly when the file says. */
  function length(item) {
    if (item.samples && item.sample_rate) return item.samples / item.sample_rate;
    return (item.duration_ms || 0) / 1000;
  }

  async function api(path) {
    const r = await fetch(path, { headers: { accept: "application/json" } });
    if (r.status === 401 || r.redirected) throw new Error("Signed out. Sign in again.");
    if (!r.ok) throw new Error("Could not load the tracks.");
    return r.json();
  }

  const clone = (items) => items.map((x) => ({ ...x }));

  function shuffleFrom(list, from) {
    for (let i = list.length - 1; i > from; i--) {
      const j = from + 1 + Math.floor(Math.random() * (i - from));
      [list[i], list[j]] = [list[j], list[i]];
    }
  }

  async function playItems(items, startIndex = 0, shuffle = false) {
    if (!items.length) return;
    host.queue = clone(items);
    host.original = null;
    let index = Math.min(Math.max(startIndex, 0), host.queue.length - 1);
    if (shuffle) {
      host.original = host.queue.slice();
      const first = host.queue.splice(index, 1)[0];
      host.queue.unshift(first);
      shuffleFrom(host.queue, 0);
      index = 0;
    }
    host.index = index;
    host.error = null;
    engine.start(index, 0, true);
    changed();
  }

  async function enqueue(items, mode) {
    if (!items.length) return;
    const add = clone(items);
    if (host.index < 0) return playItems(add, 0);
    if (mode === "next") host.queue.splice(host.index + 1, 0, ...add);
    else host.queue.push(...add);
    if (host.original) host.original.push(...add);
    engine.requeue();
    changed();
    toast(mode === "next" ? "Playing next" : "Added to the queue");
  }

  function toggleShuffle() {
    if (host.index < 0) return;
    const cur = host.current;
    if (host.original) {
      host.queue = host.original;
      host.original = null;
      host.index = Math.max(0, host.queue.indexOf(cur));
    } else {
      host.original = host.queue.slice();
      shuffleFrom(host.queue, host.index);
    }
    engine.requeue();
    changed();
  }

  function cycleRepeat() {
    host.repeat = { off: "all", all: "one", one: "off" }[host.repeat];
    engine.requeue();
    changed();
  }

  function next() {
    const i = host.nextFrom(host.index, true);
    if (i === null) return;
    engine.jump(i);
  }

  function previous() {
    if (engine.position() > 3 || host.index <= 0) {
      engine.seek(0);
      return;
    }
    engine.jump(host.index - 1);
  }

  // ------------------------------------------------------------ ReplayGain
  /** The factor ReplayGain asks for this item (1 when off or unknown). */
  function gainFor(i) {
    const item = host.queue[i];
    if (!item || rgMode === "off") return 1;
    let album = rgMode === "album";
    if (rgMode === "auto") {
      const prev = host.queue[i - 1];
      const nxt = host.queue[i + 1];
      album = !!item.album_id && ((prev && prev.album_id === item.album_id) || (nxt && nxt.album_id === item.album_id));
    }
    const gain = album ? item.rg_album_gain ?? item.rg_track_gain : item.rg_track_gain ?? item.rg_album_gain;
    const peak = album ? item.rg_album_peak ?? item.rg_track_peak : item.rg_track_peak ?? item.rg_album_peak;
    if (gain === null || gain === undefined) return 1;
    let f = Math.pow(10, gain / 20);
    if (peak) f = Math.min(f, 1 / peak); // never clip
    return Math.min(f, 1); // an element's volume cannot exceed 1
  }

  function applyVolume(audio, i) {
    audio.volume = host.muted ? 0 : Math.max(0, Math.min(1, host.volume * gainFor(i)));
  }

  // ------------------------------------------------------------ MSE engine
  class MseEngine {
    constructor() {
      this.audio = new Audio();
      this.audio.preload = "auto";
      this.token = 0;
      this.segments = []; // { item, start, end } on the media timeline
      this.ms = null;
      this.sb = null;
      this.fetching = null;
      this.wake = null;
      this.audio.addEventListener("timeupdate", () => this.tick());
      this.audio.addEventListener("ended", () => ended());
      this.audio.addEventListener("play", changed);
      this.audio.addEventListener("pause", changed);
      setInterval(() => this.tick(), 100);
    }

    /** Begin at item `index`, `at` seconds in: a fresh MediaSource. */
    start(index, at = 0, play = true) {
      const token = ++this.token;
      if (this.fetching) this.fetching.abort();
      this.segments = [];
      this.ms = new MediaSource();
      this.sb = null;
      this.audio.src = URL.createObjectURL(this.ms);
      this.ms.addEventListener(
        "sourceopen",
        () => {
          if (token !== this.token) return;
          this.sb = this.ms.addSourceBuffer(MSE_TYPE);
          this.pump(token, index, -at, { initial: true, play });
        },
        { once: true },
      );
    }

    /** Let a waiting pump look again (the queue changed, time passed). */
    poke() {
      if (this.wake) {
        const w = this.wake;
        this.wake = null;
        w();
      }
    }

    async idle() {
      while (this.sb && this.sb.updating) await new Promise((r) => this.sb.addEventListener("updateend", r, { once: true }));
    }

    async append(token, chunk) {
      for (;;) {
        if (token !== this.token) return false;
        await this.idle();
        try {
          this.sb.appendBuffer(chunk);
          await this.idle();
          return true;
        } catch (e) {
          if (e.name !== "QuotaExceededError") throw e;
          await this.trim(true);
          await sleep(500);
        }
      }
    }

    /** Remove what has played (keep BEHIND seconds). */
    async trim(hard = false) {
      const b = this.sb && this.sb.buffered;
      if (!b || !b.length) return;
      const t = this.audio.currentTime;
      const keep = hard ? 3 : BEHIND;
      if (t - b.start(0) > keep + 1) {
        await this.idle();
        try {
          this.sb.remove(b.start(0), t - keep);
        } catch (_) {
          /* removed elsewhere */
        }
        await this.idle();
      }
    }

    ahead() {
      const b = this.sb && this.sb.buffered;
      if (!b || !b.length) return 0;
      return b.end(b.length - 1) - this.audio.currentTime;
    }

    /** Wait until there is room ahead, or something changes. */
    /** Seconds to keep ahead: AHEAD, or less where 8 MB lasts shorter. */
    limit() {
      if (!this.rate) return AHEAD;
      return Math.max(10, Math.min(AHEAD, AHEAD_BYTES / this.rate));
    }

    async room(token) {
      while (token === this.token && this.ahead() > this.limit()) {
        await this.trim();
        await new Promise((r) => {
          this.wake = r;
          setTimeout(r, 1000);
        });
      }
    }

    /**
     * Append item `index` and the ones after it, one after the other on
     * the timeline from `offset` (negative when starting `-offset` seconds
     * into a track: timeline 0 is where playback starts). Only an initial
     * pump moves the playhead; one resumed after a queue change does not.
     */
    async pump(token, index, offset, { initial = false, play = false } = {}) {
      let i = index;
      let first = initial;
      try {
        while (token === this.token && i !== null && i !== undefined) {
          const item = host.queue[i];
          if (!item) break;
          const seg = { item, start: offset, end: offset + length(item) };
          this.segments.push(seg);
          await this.idle();
          if (token !== this.token) return;
          this.sb.timestampOffset = seg.start;
          this.sb.appendWindowStart = 0;
          this.sb.appendWindowEnd = Math.max(seg.end, 0.001);
          this.sb.appendWindowStart = Math.max(0, seg.start);
          const ctl = new AbortController();
          this.fetching = ctl;
          const r = await fetch(`/stream/${item.id}/player`, { signal: ctl.signal });
          if (!r.ok || !r.body) throw new Error("Could not stream this track.");
          const reader = r.body.getReader();
          let segBytes = 0;
          for (;;) {
            await this.room(token);
            if (token !== this.token) {
              ctl.abort();
              return;
            }
            const { done, value } = await reader.read();
            if (done) break;
            for (let o = 0; o < value.byteLength; o += SLICE) {
              if (o > 0) await this.room(token);
              if (!(await this.append(token, value.subarray(o, o + SLICE)))) return;
              // Bytes per second of this track, for the byte budget.
              segBytes += Math.min(SLICE, value.byteLength - o);
              const b = this.sb.buffered;
              // Seconds of this track appended so far (trimming does not shrink it).
              const secs = b.length ? b.end(b.length - 1) - Math.max(seg.start, 0) : 0;
              if (secs > 1) this.rate = segBytes / secs;
              if (first) {
                // The first data is in: playback starts at timeline 0 (before
                // the rest of the chunk, which waits for room ahead).
                first = false;
                this.audio.currentTime = 0;
                if (play) this.audio.play().catch(() => changed());
              }
            }
          }
          this.fetching = null;
          offset = seg.end;
          // What follows, as the queue stands now; wait if nothing does.
          for (;;) {
            if (token !== this.token) return;
            const k = host.queue.indexOf(item);
            const n = k < 0 ? null : host.nextFrom(k);
            if (n !== null) {
              i = n;
              break;
            }
            if (this.ms.readyState === "open") {
              await this.idle();
              try {
                this.ms.endOfStream();
              } catch (_) {
                /* already ended */
              }
            }
            await new Promise((r) => (this.wake = r));
          }
        }
      } catch (e) {
        if (token !== this.token || e.name === "AbortError") return;
        host.error = e.message || "Playback stopped.";
        changed();
      }
    }

    /** The segment the playhead is in. */
    segmentAt(t = this.audio.currentTime) {
      return this.segments.find((s) => t >= s.start - 1e-3 && t < s.end - 1e-3) || this.segments[this.segments.length - 1];
    }

    tick() {
      if (!this.segments.length) return;
      const seg = this.segmentAt();
      const k = seg ? host.queue.indexOf(seg.item) : -1;
      if (k >= 0 && k !== host.index) {
        host.index = k;
        changed();
      }
      applyVolume(this.audio, host.index);
      progress();
      this.poke();
    }

    /** The upcoming queue changed: cut what was appended past the first
        segment that no longer follows, and append from there. */
    async requeue() {
      if (!this.segments.length) return;
      const cur = this.segmentAt();
      let ci = this.segments.indexOf(cur);
      let expected = host.queue.indexOf(cur.item);
      let cut = -1;
      for (let s = ci + 1; s < this.segments.length; s++) {
        expected = expected < 0 ? null : host.nextFrom(expected);
        if (expected === null || host.queue[expected] !== this.segments[s].item) {
          cut = s;
          break;
        }
      }
      if (cut < 0) {
        this.poke(); // something may now follow the last segment
        return;
      }
      const token = ++this.token;
      if (this.fetching) this.fetching.abort();
      this.poke();
      const from = this.segments[cut].start;
      this.segments = this.segments.slice(0, cut);
      await this.idle();
      if (token !== this.token) return;
      try {
        // An aborted download may leave the parser mid-segment; reset it
        // (allowed only while open; after endOfStream it is at rest).
        if (this.ms.readyState === "open") this.sb.abort();
        this.sb.remove(from, Infinity);
      } catch (_) {
        /* nothing buffered there */
      }
      await this.idle();
      const prev = this.segments[cut - 1];
      const n = host.nextFrom(host.queue.indexOf(prev.item));
      if (n === null) return;
      this.pump(token, n, prev.end);
    }

    isBuffered(t) {
      const b = this.sb && this.sb.buffered;
      if (!b) return false;
      for (let r = 0; r < b.length; r++) if (t >= b.start(r) && t < b.end(r) - 0.05) return true;
      return false;
    }

    jump(i) {
      const seg = this.segments.find((s) => s.item === host.queue[i]);
      if (seg && this.isBuffered(Math.max(seg.start, 0) + 0.01)) {
        this.audio.currentTime = Math.max(seg.start, 0) + 0.001;
        if (this.audio.paused) this.audio.play().catch(() => {});
        return;
      }
      host.index = i;
      this.start(i, 0, true);
      changed();
    }

    seek(sec) {
      const seg = this.segmentAt();
      if (!seg) return;
      const target = seg.start + Math.max(0, Math.min(sec, length(seg.item) - 0.05));
      if (this.isBuffered(target)) this.audio.currentTime = Math.max(0, target);
      else this.start(host.queue.indexOf(seg.item), sec, !this.audio.paused);
    }

    position() {
      const seg = this.segmentAt();
      return seg ? Math.max(0, this.audio.currentTime - seg.start) : 0;
    }

    toggle() {
      if (this.audio.paused) this.audio.play().catch(() => {});
      else this.audio.pause();
    }

    get paused() {
      return this.audio.paused;
    }

    debug() {
      const b = this.sb && this.sb.buffered;
      const ranges = [];
      if (b) for (let r = 0; r < b.length; r++) ranges.push([b.start(r), b.end(r)]);
      return { engine: "mse", ranges, segments: this.segments.map((s) => [s.item.id, s.start, s.end]), time: this.audio.currentTime };
    }
  }

  // -------------------------------------------------------- element engine
  class ElementEngine {
    constructor() {
      this.els = [new Audio(), new Audio()];
      this.active = 0;
      this.loaded = [null, null]; // item per element
      for (const [n, el] of this.els.entries()) {
        el.preload = "auto";
        el.addEventListener("ended", () => n === this.active && this.advance());
        el.addEventListener("timeupdate", () => n === this.active && this.tick());
        el.addEventListener("play", changed);
        el.addEventListener("pause", changed);
      }
    }

    url(item) {
      return `/stream/${item.id}/${quality === "original" ? "original" : quality}`;
    }

    get audio() {
      return this.els[this.active];
    }

    load(el, n, item) {
      if (this.loaded[n] !== item) {
        el.src = this.url(item);
        this.loaded[n] = item;
      }
    }

    start(index, at = 0, play = true) {
      const item = host.queue[index];
      if (!item) return;
      this.load(this.audio, this.active, item);
      this.audio.currentTime = at;
      applyVolume(this.audio, index);
      if (play) this.audio.play().catch(() => changed());
    }

    tick() {
      applyVolume(this.audio, host.index);
      progress();
      // Preload the next track near the end of this one.
      const left = (this.audio.duration || 0) - this.audio.currentTime;
      const n = host.nextFrom(host.index);
      if (n !== null && left < 20 && n !== host.index) {
        const other = 1 - this.active;
        this.load(this.els[other], other, host.queue[n]);
      }
    }

    advance() {
      const n = host.nextFrom(host.index);
      if (n === null) return ended();
      const other = 1 - this.active;
      if (this.loaded[other] === host.queue[n] && n !== host.index) {
        this.active = other;
      }
      host.index = n;
      this.start(n, 0, true);
      changed();
    }

    requeue() {
      const n = host.nextFrom(host.index);
      const other = 1 - this.active;
      if (n === null || this.loaded[other] !== host.queue[n]) this.loaded[other] = null;
    }

    jump(i) {
      host.index = i;
      this.audio.pause();
      this.start(i, 0, true);
      changed();
    }

    seek(sec) {
      this.audio.currentTime = Math.max(0, sec);
    }

    position() {
      return this.audio.currentTime || 0;
    }

    toggle() {
      if (this.audio.paused) this.audio.play().catch(() => {});
      else this.audio.pause();
    }

    get paused() {
      return this.audio.paused;
    }

    debug() {
      return { engine: "elements", time: this.audio.currentTime };
    }
  }

  const engine = useMse ? new MseEngine() : new ElementEngine();

  function ended() {
    changed();
  }

  // -------------------------------------------------------------------- UI
  const clock = (s) => {
    s = Math.max(0, Math.floor(s || 0));
    const m = Math.floor(s / 60);
    return `${m}:${String(s % 60).padStart(2, "0")}`;
  };
  const seekInput = $(".player-seek");
  let seeking = false;

  function progress() {
    const item = host.current;
    const len = item ? length(item) : 0;
    const pos = engine.position();
    $('[data-time="position"]').textContent = clock(seeking ? (seekInput.value / 1000) * len : pos);
    $('[data-time="duration"]').textContent = clock(len);
    if (!seeking) seekInput.value = len ? Math.round((pos / len) * 1000) : 0;
    bar.querySelector(".player-line").style.setProperty("--progress", len ? `${(pos / len) * 100}%` : "0%");
    followLyrics(false);
    listenTick();
    if ("mediaSession" in navigator && item && len && navigator.mediaSession.setPositionState) {
      try {
        navigator.mediaSession.setPositionState({ duration: len, position: Math.min(pos, len), playbackRate: 1 });
      } catch (_) {
        /* not supported here */
      }
    }
  }

  function setAccent(el, accent) {
    if (accent && /^#[0-9a-f]{6}$/i.test(accent)) el.style.setProperty("--accent-source", accent);
    else el.style.removeProperty("--accent-source");
  }

  function art(img, item, size) {
    if (item && item.cover) {
      img.src = `/art/${item.cover}/${size}`;
      img.hidden = false;
    } else {
      img.removeAttribute("src");
      img.hidden = true;
    }
  }

  let shownId = null;
  function changed() {
    const item = host.current;
    const has = !!item;
    for (const b of bar.querySelectorAll("button[data-action]")) {
      if (!["expand", "mute"].includes(b.dataset.action)) b.disabled = !has;
    }
    seekInput.disabled = !has;
    bar.dataset.state = !has ? "idle" : engine.paused ? "paused" : "playing";
    const toggle = $('[data-action="toggle"]');
    toggle.setAttribute("aria-label", engine.paused ? "Play" : "Pause");
    $('[data-action="shuffle"]').setAttribute("aria-pressed", host.original ? "true" : "false");
    const rep = $('[data-action="repeat"]');
    rep.dataset.repeat = host.repeat;
    rep.setAttribute("aria-label", `Repeat: ${host.repeat}`);
    rep.setAttribute("aria-pressed", host.repeat === "off" ? "false" : "true");
    $('[data-action="mute"]').setAttribute("aria-pressed", host.muted ? "true" : "false");

    $(".player-title").textContent = has ? item.title || "Untitled" : "Nothing playing";
    $(".player-subtitle").textContent = host.error || (has ? [item.artist, item.album].filter(Boolean).join(" · ") : "Pick an album to start");
    if (has && shownId !== item.id) {
      shownId = item.id;
      showLike(item);
      art($(".player-art img"), item, 256);
      setAccent(bar, item.accent);
      setAccent(panel, item.accent);
      media(item);
    }
    if (!has) {
      shownId = null;
      art($(".player-art img"), null);
    }
    renderPanel();
    markRows();
    progress();
    save();
  }

  /** The player bar's heart follows the playing track. */
  async function showLike(item) {
    const add = $(".player-add");
    if (add) {
      add.dataset.addToPlaylist = String(item.id);
      add.hidden = false;
    }
    const heart = $(".player-like");
    if (!heart) return;
    heart.dataset.likeTrack = String(item.id);
    heart.setAttribute("aria-pressed", "false");
    heart.hidden = false;
    try {
      const r = await api(`/api/likes/track/${item.id}`);
      if (heart.dataset.likeTrack === String(item.id)) heart.setAttribute("aria-pressed", r.liked ? "true" : "false");
    } catch (_) {
      /* the heart stays empty */
    }
  }

  function markRows() {
    const id = host.current && String(host.current.id);
    for (const row of document.querySelectorAll(".track-row[data-track-id]")) {
      if (id && row.dataset.trackId === id) row.dataset.state = "playing";
      else if (row.dataset.state === "playing") delete row.dataset.state;
    }
  }

  function renderPanel() {
    if (!panel) return;
    const item = host.current;
    panel.querySelector(".now-playing-title").textContent = item ? item.title || "Untitled" : "Nothing playing";
    panel.querySelector(".now-playing-subtitle").textContent = item ? [item.artist, item.album].filter(Boolean).join(" · ") : "";
    art(panel.querySelector(".now-playing-art img"), item, 1024);
    const list = panel.querySelector(".queue-list");
    list.replaceChildren();
    let i = host.index;
    const seen = new Set();
    for (let n = 0; n < 50; n++) {
      i = i < 0 ? null : host.nextFrom(i, true);
      if (i === null || seen.has(i)) break;
      seen.add(i);
      const it = host.queue[i];
      const li = document.createElement("li");
      li.className = "queue-item";
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "queue-jump";
      btn.dataset.queueIndex = String(i);
      const t = document.createElement("span");
      t.className = "queue-title";
      t.textContent = it.title || "Untitled";
      const a = document.createElement("span");
      a.className = "queue-artist";
      a.textContent = it.artist || "";
      btn.append(t, a);
      li.append(btn);
      list.append(li);
    }
    panel.querySelector(".queue-empty").hidden = list.children.length > 0;
    showLyrics();
  }

  // ---------------------------------------------------------------- listens
  // Decision 44: a listen is a track of 30 s or more heard for half its
  // length or 4 minutes. Heard time grows only while playing and only by
  // what the clock allows, so a seek forward is not heard. A listen is
  // reported once, with an id made here (decision 45); unsent ones wait in
  // local storage and go with the next report or after a reload.
  const LISTEN_KEY = "cdrack.listens." + (bar.dataset.user || "0");
  const lt = { track: null, clientId: null, startedAt: 0, heard: 0, lastPos: null, lastAt: 0, sent: false };

  function uuid() {
    if (crypto.randomUUID) return crypto.randomUUID();
    // Plain http on a LAN has no randomUUID: a v4 UUID from random bytes.
    const b = crypto.getRandomValues(new Uint8Array(16));
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    const h = [...b].map((x) => x.toString(16).padStart(2, "0")).join("");
    return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
  }

  function newListen(item) {
    Object.assign(lt, { track: item.id, clientId: uuid(), startedAt: Date.now(), heard: 0, lastPos: null, sent: false });
    // Connected to Last.fm: tell it what started (best effort).
    if (bar.dataset.lastfm === "on") {
      fetch("/api/now-playing", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ track: item.id }),
        credentials: "same-origin",
      }).catch(() => {});
    }
  }

  function listenTick() {
    const item = host.current;
    if (!item) return;
    const pos = engine.position();
    const now = performance.now();
    if (lt.track !== item.id) newListen(item);
    // Back to the start after hearing some (repeat one, previous): a new listen.
    else if (lt.lastPos !== null && pos < 2 && pos + 2 < lt.lastPos && lt.heard > 5) newListen(item);
    if (!engine.paused && lt.lastPos !== null) {
      const moved = pos - lt.lastPos;
      const wall = (now - lt.lastAt) / 1000;
      if (moved > 0 && moved <= wall * 1.5 + 0.5) lt.heard += moved;
    }
    lt.lastPos = pos;
    lt.lastAt = now;
    const ms = Math.round(length(item) * 1000);
    const need = ms >= 30000 ? Math.min(ms / 2, 240000) : null;
    if (!lt.sent && need !== null && lt.heard * 1000 >= need) {
      lt.sent = true;
      queueListen({ id: lt.clientId, track: item.id, started_at: lt.startedAt, played_ms: Math.round(lt.heard * 1000) });
    }
  }

  function pendingListens() {
    try {
      return JSON.parse(localStorage.getItem(LISTEN_KEY) || "[]");
    } catch (_) {
      return [];
    }
  }

  function queueListen(l) {
    try {
      localStorage.setItem(LISTEN_KEY, JSON.stringify([...pendingListens(), l].slice(-1000)));
    } catch (_) {
      /* storage full or off: the report below still goes */
    }
    flushListens([l]);
  }

  let flushing = false;
  async function flushListens(extra = []) {
    if (flushing) return;
    const stored = pendingListens();
    const batch = (stored.length ? stored : extra).slice(0, 200);
    if (!batch.length) return;
    flushing = true;
    try {
      const r = await fetch("/api/listens", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ listens: batch }),
        credentials: "same-origin",
        keepalive: true,
      });
      // Kept or refused for good: either way not to be sent again.
      if (r.ok) {
        const done = new Set(batch.map((l) => l.id));
        localStorage.setItem(LISTEN_KEY, JSON.stringify(pendingListens().filter((l) => !done.has(l.id))));
      }
    } catch (_) {
      /* offline: the next report or reload sends them */
    } finally {
      flushing = false;
    }
  }
  addEventListener("online", () => flushListens());

  // ----------------------------------------------------------------- lyrics
  function setView(v) {
    ly.view = v;
    try {
      localStorage.setItem("cdrack.panelView", v);
    } catch (_) {
      /* storage off */
    }
    if (!panel) return;
    panel.querySelector(".up-next").hidden = v !== "queue";
    panel.querySelector(".lyrics-view").hidden = v !== "lyrics";
    for (const b of panel.querySelectorAll('[data-action="view"]')) {
      b.setAttribute("aria-pressed", b.dataset.view === v ? "true" : "false");
    }
    showLyrics();
  }

  const SOURCES = { embedded: "From the file", sidecar: "From the .lrc file", lrclib: "From LRCLIB", owner: "Edited" };

  /** Render the playing track's lyrics, fetched once per track. */
  async function showLyrics() {
    if (!panel || panel.hidden || ly.view !== "lyrics") return;
    const view = panel.querySelector(".lyrics-view");
    const item = host.current;
    const id = item ? item.id : null;
    if (id === ly.shownFor) return followLyrics(true);
    ly.shownFor = id;
    ly.lines = [];
    ly.current = -2;
    const list = view.querySelector(".lyrics-lines");
    const empty = view.querySelector(".lyrics-empty");
    const edit = view.querySelector(".lyrics-edit");
    const lookup = view.querySelector(".lyrics-lookup");
    list.replaceChildren();
    empty.hidden = true;
    edit.hidden = true;
    lookup.hidden = true;
    view.querySelector(".lyrics-source").textContent = "";
    view.querySelector(".lyrics-message").textContent = ly.message && ly.message.id === id ? ly.message.text : "";
    if (id === null) {
      empty.hidden = false;
      return;
    }
    let data = ly.cache.get(id);
    if (!data) {
      try {
        data = await api(`/api/lyrics/${id}`);
      } catch (_) {
        data = { source: null, synced: false, lines: [], editable: false };
      }
      ly.cache.set(id, data);
    }
    if (ly.shownFor !== id) return; // the track changed meanwhile
    list.dataset.synced = data.synced ? "true" : "false";
    for (const l of data.lines) {
      const li = document.createElement("li");
      let el;
      if (data.synced && l.ms !== null) {
        el = document.createElement("button");
        el.type = "button";
        el.dataset.lyricMs = String(l.ms);
        ly.lines.push({ ms: l.ms, el });
      } else {
        el = document.createElement("p");
      }
      el.className = "lyric-line";
      el.textContent = l.text || (data.synced ? "\u266a" : "");
      li.append(el);
      list.append(li);
    }
    empty.hidden = data.lines.length > 0;
    view.querySelector(".lyrics-source").textContent = SOURCES[data.source] || "";
    if (data.editable || data.lookup) {
      edit.href = `/tracks/${id}/lyrics`;
      edit.textContent = data.editable ? "Edit lyrics" : "Lyrics page";
      edit.hidden = false;
    }
    // The owner or an admin may ask LRCLIB now (decision 89).
    if (data.lookup && !data.synced) {
      lookup.textContent = data.lines.length ? "Find synced lyrics" : "Find lyrics";
      lookup.disabled = false;
      lookup.hidden = false;
    }
    followLyrics(true);
  }

  /** Ask LRCLIB about the playing track now, then show what came back. */
  async function lookUpLyrics(button) {
    const id = ly.shownFor;
    if (id === null || id === undefined) return;
    button.disabled = true;
    const say = (text) => {
      ly.message = { id, text };
      if (ly.shownFor === id) panel.querySelector(".lyrics-message").textContent = text;
    };
    say("Asking LRCLIB…");
    try {
      const r = await fetch(`/api/lyrics/${id}/lookup`, {
        method: "POST",
        headers: { accept: "application/json" },
        credentials: "same-origin",
      });
      const data = await r.json().catch(() => ({}));
      if (!r.ok) {
        button.disabled = false;
        return say(data.error || "LRCLIB could not be asked.");
      }
      ly.cache.set(id, data);
      ly.message = { id, text: data.message || "" };
      ly.shownFor = undefined; // render again
      showLyrics();
    } catch (_) {
      button.disabled = false;
      say("LRCLIB could not be asked.");
    }
  }

  /** Mark the line playing now and keep it in view (unless the listener
   *  scrolled in the last few seconds). */
  function followLyrics(force) {
    if (!ly.lines.length || !panel || panel.hidden || ly.view !== "lyrics") return;
    const ms = engine.position() * 1000;
    let lo = 0;
    let hi = ly.lines.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (ly.lines[mid].ms <= ms) lo = mid + 1;
      else hi = mid;
    }
    const idx = lo - 1;
    if (idx === ly.current && !force) return;
    ly.current = idx;
    ly.lines.forEach((l, i) => {
      if (i < idx) l.el.dataset.state = "past";
      else if (i === idx) l.el.dataset.state = "current";
      else delete l.el.dataset.state;
    });
    if (idx >= 0 && Date.now() - ly.userScrolled > 4000) {
      const reduce = matchMedia("(prefers-reduced-motion: reduce)").matches;
      ly.lines[idx].el.scrollIntoView({ block: "center", behavior: reduce ? "auto" : "smooth" });
    }
  }

  if (panel) {
    const mark = () => (ly.userScrolled = Date.now());
    panel.addEventListener("wheel", mark, { passive: true });
    panel.addEventListener("touchmove", mark, { passive: true });
  }

  function media(item) {
    if (!("mediaSession" in navigator)) return;
    navigator.mediaSession.metadata = new MediaMetadata({
      title: item.title || "Untitled",
      artist: item.artist || "",
      album: item.album || "",
      artwork: item.cover
        ? [256, 512, 1024].map((s) => ({ src: `/art/${item.cover}/${s}`, sizes: `${s}x${s}`, type: "image/jpeg" }))
        : [],
    });
  }

  if ("mediaSession" in navigator) {
    const ms = navigator.mediaSession;
    const handlers = {
      play: () => engine.paused && engine.toggle(),
      pause: () => !engine.paused && engine.toggle(),
      previoustrack: previous,
      nexttrack: next,
      seekto: (d) => engine.seek(d.seekTime),
      seekbackward: (d) => engine.seek(engine.position() - (d.seekOffset || 10)),
      seekforward: (d) => engine.seek(engine.position() + (d.seekOffset || 10)),
    };
    for (const [k, f] of Object.entries(handlers)) {
      try {
        ms.setActionHandler(k, f);
      } catch (_) {
        /* not supported here */
      }
    }
  }

  let toastTimer = null;
  function toast(text) {
    const sub = $(".player-subtitle");
    sub.textContent = text;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => changed(), 1800);
  }

  function setVolume(v) {
    host.volume = Math.max(0, Math.min(1, v));
    $(".player-volume").value = Math.round(host.volume * 100);
    applyVolume(engine.audio, host.index);
    localStorage.setItem("cdrack.volume", String(host.volume));
  }

  function expand(open) {
    if (!panel) return;
    panel.hidden = !open;
    document.documentElement.toggleAttribute("data-now-playing", open);
    if (open) {
      panel.querySelector('[data-action="collapse"]').focus();
      setView(ly.view);
    }
  }

  // ----------------------------------------------------------- persistence
  let saveTimer = null;
  function save() {
    clearTimeout(saveTimer);
    saveTimer = setTimeout(() => {
      try {
        localStorage.setItem(
          storeKey,
          JSON.stringify({
            ids: host.queue.map((x) => x.id),
            index: host.index,
            position: engine.position(),
            repeat: host.repeat,
          }),
        );
      } catch (_) {
        /* storage full or off */
      }
    }, 300);
  }
  setInterval(() => !engine.paused && save(), 5000);

  async function restore() {
    const v = parseFloat(localStorage.getItem("cdrack.volume"));
    if (!Number.isNaN(v)) host.volume = v;
    $(".player-volume").value = Math.round(host.volume * 100);
    let saved = null;
    try {
      saved = JSON.parse(localStorage.getItem(storeKey) || "null");
    } catch (_) {
      saved = null;
    }
    if (!saved || !saved.ids || !saved.ids.length) return changed();
    try {
      const items = await api(`/api/queue/tracks?ids=${saved.ids.slice(0, 1000).join(",")}`);
      if (!items.length) return changed();
      host.queue = items;
      host.index = Math.min(Math.max(saved.index || 0, 0), items.length - 1);
      host.repeat = ["off", "all", "one"].includes(saved.repeat) ? saved.repeat : "off";
      engine.start(host.index, saved.position || 0, false);
    } catch (_) {
      /* start empty */
    }
    changed();
  }

  // --------------------------------------------------------------- actions
  async function act(fn) {
    try {
      await fn();
    } catch (e) {
      host.error = e.message || "Something went wrong.";
      changed();
      setTimeout(() => {
        host.error = null;
        changed();
      }, 4000);
    }
  }

  document.addEventListener("click", (ev) => {
    const t = ev.target instanceof Element ? ev.target : null;
    if (!t) return;
    const play = t.closest("[data-play-album]");
    if (play) {
      ev.preventDefault();
      const shuffle = play.dataset.shuffle === "on";
      const start = parseInt(play.dataset.index || "0", 10);
      return act(async () => playItems(await api(`/api/queue/album/${play.dataset.playAlbum}`), start, shuffle));
    }
    // A row of a long list: its position, the list given once on the list.
    const from = t.closest("[data-play-from]");
    const list = from && from.closest("[data-play-list]");
    if (list) {
      ev.preventDefault();
      const start = parseInt(from.dataset.playFrom || "0", 10);
      return act(async () => playItems(await api(`/api/queue/tracks?ids=${list.dataset.playList}`), start, false));
    }
    const playTracks = t.closest("[data-play-tracks]");
    if (playTracks) {
      ev.preventDefault();
      const shuffle = playTracks.dataset.shuffle === "on";
      const start = parseInt(playTracks.dataset.index || "0", 10);
      return act(async () => playItems(await api(`/api/queue/tracks?ids=${playTracks.dataset.playTracks}`), start, shuffle));
    }
    const qa = t.closest("[data-queue-album]");
    if (qa) {
      ev.preventDefault();
      return act(async () => enqueue(await api(`/api/queue/album/${qa.dataset.queueAlbum}`), qa.dataset.mode));
    }
    const qt = t.closest("[data-queue-tracks]");
    if (qt) {
      ev.preventDefault();
      return act(async () => enqueue(await api(`/api/queue/tracks?ids=${qt.dataset.queueTracks}`), qt.dataset.mode));
    }
    const lyric = t.closest("[data-lyric-ms]");
    if (lyric) return engine.seek(parseInt(lyric.dataset.lyricMs, 10) / 1000);
    // Editing lyrics is a page: the panel makes way for it.
    if (t.closest(".lyrics-edit")) expand(false);
    const look = t.closest("[data-lyrics-lookup]");
    if (look) return lookUpLyrics(look);
    const jumpTo = t.closest("[data-queue-index]");
    if (jumpTo) return engine.jump(parseInt(jumpTo.dataset.queueIndex, 10));
    const action = t.closest("[data-action]");
    if (action && (bar.contains(action) || (panel && panel.contains(action)))) {
      ({
        toggle: () => engine.toggle(),
        next,
        previous,
        shuffle: toggleShuffle,
        repeat: cycleRepeat,
        mute: () => {
          host.muted = !host.muted;
          applyVolume(engine.audio, host.index);
          changed();
        },
        expand: () => expand(panel.hidden),
        collapse: () => expand(false),
        view: () => setView(action.dataset.view),
      })[action.dataset.action]?.();
      return;
    }
    // A click on a track row's text plays it too (its play button knows how).
    const row = t.closest(".track-row");
    if (row && !t.closest("a, button, input, select")) row.querySelector(".track-play")?.click();
  });

  seekInput.addEventListener("input", () => {
    seeking = true;
    progress();
  });
  seekInput.addEventListener("change", () => {
    seeking = false;
    const item = host.current;
    if (item) engine.seek((seekInput.value / 1000) * length(item));
  });
  $(".player-volume").addEventListener("input", (e) => setVolume(e.target.value / 100));

  document.addEventListener("keydown", (ev) => {
    if (ev.ctrlKey || ev.metaKey || ev.altKey) return;
    const t = ev.target instanceof Element ? ev.target : null;
    const typing = t && t.closest("input, textarea, select, [contenteditable]");
    if (typing) return;
    if (ev.key === "Escape" && panel && !panel.hidden) return expand(false);
    if (host.index < 0) return;
    const onControl = t && t.closest("button, a");
    const k = ev.key;
    if ((k === " " && !onControl) || k === "k" || k === "K") {
      ev.preventDefault();
      engine.toggle();
    } else if (k === "ArrowLeft" || k === "ArrowRight") {
      ev.preventDefault();
      engine.seek(engine.position() + (k === "ArrowLeft" ? -5 : 5));
    } else if (k === "j" || k === "l") {
      engine.seek(engine.position() + (k === "j" ? -10 : 10));
    } else if (k === "N" && ev.shiftKey) {
      next();
    } else if (k === "P" && ev.shiftKey) {
      previous();
    } else if (k === "m" || k === "M") {
      host.muted = !host.muted;
      applyVolume(engine.audio, host.index);
      changed();
    }
  });

  // Pages swap under the island: mark the playing row on the new page.
  document.addEventListener("htmx:afterSettle", markRows);
  document.addEventListener("htmx:historyRestore", markRows);

  // For tests and the curious: the engine's state, and the element it plays
  // through (tests tap it to measure gaps).
  window.cdrackPlayer = Object.freeze({
    element: () => engine.audio,
    state: () => ({
      index: host.index,
      ids: host.queue.map((x) => x.id),
      paused: engine.paused,
      position: engine.position(),
      repeat: host.repeat,
      shuffled: !!host.original,
      ...engine.debug(),
    }),
  });

  restore();
  flushListens();
}
