// Choicer Splicer: "Make a pack" (movie clip -> Choicer Voicer dub pack).
// Shares helpers with main.js ($, show, toast, invoke, listen, dialog, timecode, parseTime, errText).

const PM_COLORS = ["#77CBB9", "#75B8C8", "#f2c66d", "#f28b82", "#c3a6ff", "#9be37b", "#ffb37a", "#7aa7ff", "#e58ad6", "#a8d8a0"];
const PM_UNASSIGNED = "#8a9499";
const PM = {
  source: null,
  info: null,
  start: 0,
  end: 0,
  view: null,          // prepared clip (peaks, db, regions, preview…)
  dialogue: "centre",
  textPath: null,
  parsed: null,
  lines: [],           // PackLine objects (+ _k client key)
  chars: [],
  sel: null,           // _k of the selected line
  undo: [],
  redo: [],
  zoom: 80,            // pixels per second
  scroll: 0,           // seconds at the left edge
  playhead: 0,
  busy: null,
  lastFolder: null,
  nextKey: 1,
  lineAudio: null,
  playingLine: null,
};

// ---------- mode switch ----------
function pmSetMode(pack) {
  show($("merge-view"), !pack);
  show($("pack-view"), pack);
  $("mode-merge").classList.toggle("active", !pack);
  $("mode-pack").classList.toggle("active", pack);
  $("mode-merge").setAttribute("aria-selected", String(!pack));
  $("mode-pack").setAttribute("aria-selected", String(pack));
  show($("refresh"), !pack);
  if (pack) requestAnimationFrame(pmDraw);
}
$("mode-merge").onclick = () => pmSetMode(false);
$("mode-pack").onclick = () => pmSetMode(true);

// ---------- helpers ----------
const pmShort = (s) => {
  if (!Number.isFinite(s)) return "?";
  const m = Math.floor(s / 60);
  const sec = s - m * 60;
  return `${m}:${sec.toFixed(3).padStart(6, "0")}`;
};
const pmColor = (who) => {
  const i = PM.chars.indexOf(who);
  return i < 0 ? PM_UNASSIGNED : PM_COLORS[i % PM_COLORS.length];
};
const pmSelLine = () => PM.lines.find((l) => l._k === PM.sel) || null;
const pmKey = (l) => { if (!l._k) l._k = PM.nextKey++; return l; };

function pmFlags(lines) {
  // Mirrors splicer_core::packmaker::lines::refresh_flags.
  for (const l of lines) {
    l.flags = (l.flags || []).filter((f) => f === "low_confidence" || f === "not_found" || f === "hard_cut");
    if (l.flags.includes("not_found")) continue;
    if (!l.speaker || !l.speaker.trim()) l.flags.push("no_speaker");
    const len = l.end - l.start;
    if (len > 6.3) l.flags.push("too_long");
    if (len < 0.35) l.flags.push("too_short");
    if (lines.some((o) => o !== l && !o.flags?.includes("not_found") && o.start < l.end - 0.02 && o.end > l.start + 0.02)) l.flags.push("overlap");
  }
}
const PM_FLAG_TEXT = {
  no_speaker: "no character",
  too_long: "over 6 s",
  too_short: "very short",
  low_confidence: "check timing",
  not_found: "not found in the audio",
  overlap: "overlaps another line",
  hard_cut: "cut mid-word",
};

function pmCommit(snapshot) {
  if (snapshot !== undefined) {
    PM.undo.push(snapshot);
    if (PM.undo.length > 200) PM.undo.shift();
    PM.redo = [];
  }
  PM.lines.sort((a, b) => a.start - b.start);
  PM.lines.forEach((l, i) => (l.id = i + 1));
  pmFlags(PM.lines);
  pmRenderAll();
}
const pmSnapshot = () => JSON.stringify({ lines: PM.lines, chars: PM.chars });
function pmRestore(json) {
  const s = JSON.parse(json);
  PM.lines = s.lines;
  PM.chars = s.chars;
  pmCommit();
}
function pmUndo() { if (!PM.undo.length) return; PM.redo.push(pmSnapshot()); pmRestore(PM.undo.pop()); }
function pmRedo() { if (!PM.redo.length) return; PM.undo.push(pmSnapshot()); pmRestore(PM.redo.pop()); }

// ---------- step 1: source ----------
async function pmPickSource(path) {
  PM.source = path;
  $("pm-source").value = path;
  $("pm-source-info").textContent = "Reading…";
  try {
    const m = await invoke("probe_media", { path });
    PM.info = m;
    const parts = [];
    if (m.height) parts.push(`${m.width}×${m.height}`);
    if (m.color_transfer === "smpte2084" || m.color_transfer === "arib-std-b67") parts.push("HDR (will be converted)");
    if (m.audio_layout || m.audio_channels) parts.push(m.audio_layout || `${m.audio_channels} ch`);
    if (m.duration) parts.push(timecode(m.duration));
    $("pm-source-info").textContent = parts.join(" · ");
    const surround = (m.audio_channels || 2) >= 6;
    $("pm-dialogue").querySelector('option[value="centre"]').disabled = !surround;
    $("pm-dialogue").value = surround ? "centre" : "ai";
    $("pm-start").value = "0:00";
    $("pm-end").value = m.duration ? timecode(m.duration) : "";
    if (!$("pm-title").value) $("pm-title").value = fileName(path).replace(/\.[^.]+$/, "");
    pmDialogueNote();
  } catch (e) {
    $("pm-source-info").textContent = errText(e);
  }
}
$("pm-pick-source").onclick = async () => {
  const p = await dialog.open({ title: "Choose a movie or clip", multiple: false, filters: [{ name: "Video", extensions: ["mkv", "mp4", "m4v", "mov", "avi", "webm", "ts", "m2ts", "ogv"] }, { name: "All files", extensions: ["*"] }] });
  if (p) pmPickSource(p);
};

async function pmVadNote() {
  const note = $("pm-vad-note");
  try {
    const ai = await invoke("ai_status");
    const m = ai.vad;
    note.innerHTML = "";
    if (m && m.installed && ai.runtime_installed) {
      note.textContent = "Speech is found with the Silero speech detector.";
    } else if (m) {
      note.append("Speech is found with the built-in level detector. ");
      const b = document.createElement("button");
      b.className = "ghost"; b.textContent = ai.runtime_installed ? `Get the Silero detector (about ${m.approx_mb} MB)` : `Get the Silero detector (about ${m.approx_mb} MB, plus the AI runtime once)`;
      b.title = `${m.blurb}\n${m.credit}\nLicence: ${m.licence}`;
      b.onclick = () => pmDownloadModel(m.id);
      note.append(b);
    }
  } catch { note.textContent = ""; }
}

async function pmDialogueNote() {
  pmVadNote();
  const v = $("pm-dialogue").value;
  const note = $("pm-dialogue-note");
  if (v === "centre") note.textContent = "Films mix dialogue into the centre channel, so the lines come out clean and the backing keeps everything else.";
  else if (v === "mix") note.textContent = "Lines will include music and effects, and the pack gets no backing track. Use only for testing.";
  else {
    note.textContent = "";
    try {
      const ai = await invoke("ai_status");
      const m = ai.models.find((x) => x.id === ai.selected);
      if (m && (!m.installed || !ai.runtime_installed)) {
        note.innerHTML = "";
        note.append(`The ${m.name} voice model isn't downloaded yet. `);
        const b = document.createElement("button");
        b.className = "ghost"; b.textContent = `Download (about ${m.approx_mb} MB)`;
        b.onclick = () => pmDownloadModel(ai.selected);
        note.append(b);
      } else if (m) note.textContent = `${m.name} separates the voices on your PC. It takes a minute or two the first time.`;
    } catch { /* AI status is optional */ }
  }
}
$("pm-dialogue").onchange = pmDialogueNote;

async function pmDownloadModel(id) {
  if (state.busy || PM.busy) return toast("Wait for the current job to finish first.");
  pmSetBusy("ai-download");
  try {
    await invoke("ai_download", { model: id });
    toast("Model ready.");
  } catch (e) { if (errText(e) !== "cancelled") pmError(e); }
  finally { pmSetBusy(null); pmDialogueNote(); }
}

$("pm-prepare").onclick = () => pmPrepare();
async function pmPrepare(keepLines) {
  if (!PM.source) return toast("Choose a movie or clip first.");
  const start = parseTime($("pm-start").value) ?? 0;
  const end = parseTime($("pm-end").value) ?? PM.info?.duration;
  if (!Number.isFinite(start) || !Number.isFinite(end) || end <= start) return pmError("Check the From and To times.");
  pmSetBusy("pm-prepare");
  pmError(null);
  try {
    const view = await invoke("pm_prepare", { args: { source: PM.source, start, end, dialogue: $("pm-dialogue").value, preview: true } });
    PM.view = view;
    PM.start = start; PM.end = end;
    PM.dialogue = $("pm-dialogue").value;
    const v = $("pm-video");
    show(v, !!view.preview); show($("pm-novideo"), !view.preview);
    if (view.preview) { v.src = window.__TAURI__.core.convertFileSrc(view.preview); v.load(); }
    pmWarnings(view.warnings);
    show($("pm-empty"), false); show($("pm-work"), true);
    // Fit up to 40 s of the clip in view.
    const fit = (pmCanvas.parentElement.clientWidth - PM_LEFT - 10) / Math.min(view.duration, 40);
    PM.zoom = Math.max(8, Math.min(400, fit || 80));
    PM.scroll = 0; PM.playhead = 0;
    $("pm-build").disabled = false;
    if (!keepLines) await pmBuild();
    else pmRenderAll();
  } catch (e) {
    if (errText(e) !== "cancelled") pmError(e);
  } finally { pmSetBusy(null); }
}

// ---------- step 2: text ----------
$("pm-pick-text").onclick = async () => {
  const p = await dialog.open({ title: "Choose subtitles or a script", multiple: false, filters: [{ name: "Subtitles or script", extensions: ["srt", "vtt", "ass", "ssa", "txt", "fountain", "md"] }, { name: "All files", extensions: ["*"] }] });
  if (p) pmLoadText(p);
};
async function pmLoadText(p) {
  try {
    PM.parsed = await invoke("pm_read_text", { path: p });
    PM.textPath = p;
    $("pm-text").value = p;
    const kind = { subtitles: "Subtitles", script: "Script", timestamps: "Start times" }[PM.parsed.kind];
    $("pm-text-info").textContent = `${kind}: ${PM.parsed.cues.length} lines${PM.parsed.speakers.length ? `, ${PM.parsed.speakers.length} characters (${PM.parsed.speakers.slice(0, 6).join(", ")}${PM.parsed.speakers.length > 6 ? "…" : ""})` : ", no character names"}.`;
    show($("pm-clear-text"), true);
    if (PM.view) await pmBuild();
  } catch (e) { $("pm-text-info").textContent = errText(e); }
}
$("pm-clear-text").onclick = () => {
  PM.parsed = null; PM.textPath = null;
  $("pm-text").value = ""; $("pm-text-info").textContent = "";
  show($("pm-clear-text"), false);
};
$("pm-build").onclick = async () => {
  if (PM.lines.length && !(await dialog.ask("This replaces your current lines and edits.", { title: "Split into lines again?", okLabel: "Replace", cancelLabel: "Keep mine" }))) return;
  pmBuild();
};
async function pmBuild(offset) {
  try {
    const before = PM.lines.length ? pmSnapshot() : undefined;
    const res = await invoke("pm_build_lines", { parsed: PM.parsed, offset: offset ?? null });
    PM.lines = res.lines.map(pmKey);
    const names = [...(PM.parsed?.speakers || [])];
    for (const l of PM.lines) if (l.speaker && !names.includes(l.speaker)) names.push(l.speaker);
    for (const c of PM.chars) if (!names.includes(c)) names.push(c);
    PM.chars = names;
    PM.sel = PM.lines[0]?._k ?? null;
    const r = res.report;
    let info = `${PM.lines.length} lines.`;
    if (r.source === "subtitles" && r.sync) info += ` Subtitles lined up ${r.sync.offset >= 0 ? "+" : ""}${r.sync.offset.toFixed(2)} s${r.sync.ratio !== 1 ? ` with a frame-rate fix (×${r.sync.ratio.toFixed(4)})` : ""}; ${Math.round(r.sync.coverage * 100)}% land on speech.`;
    if (r.missing) info += ` ${r.missing} script line${r.missing > 1 ? "s" : ""} not found in this clip (marked).`;
    if (r.source === "speech_only") info += " No script, so give each line a character (keys 1 to 9).";
    $("pm-build-info").textContent = info;
    const synced = r.source === "subtitles" && r.sync;
    $("pm-sync").classList.toggle("hidden", !synced);
    if (synced) $("pm-sync-offset").value = r.sync.offset.toFixed(2);
    pmCommit(before);
  } catch (e) { pmError(e); }
}

function pmSyncTo(o) {
  if (!Number.isFinite(o)) return;
  pmBuild(Math.round(o * 100) / 100);
}
$("pm-sync-offset").onchange = () => pmSyncTo(Number($("pm-sync-offset").value));
$("pm-sync-early").onclick = () => pmSyncTo(Number($("pm-sync-offset").value) - 0.1);
$("pm-sync-late").onclick = () => pmSyncTo(Number($("pm-sync-offset").value) + 0.1);
$("pm-sync-auto").onclick = () => pmBuild();

// ---------- step 3: characters ----------
function pmRenderChars() {
  const ul = $("pm-chars");
  ul.innerHTML = "";
  PM.chars.forEach((c, i) => {
    const li = document.createElement("li");
    const sw = document.createElement("span"); sw.className = "sw"; sw.style.background = pmColor(c);
    const key = document.createElement("span"); key.className = "key"; key.textContent = i < 9 ? String(i + 1) : "";
    const inp = document.createElement("input"); inp.type = "text"; inp.value = c; inp.title = "Rename everywhere";
    inp.onchange = () => {
      const nv = inp.value.trim();
      if (!nv || nv === c) { inp.value = c; return; }
      const snap = pmSnapshot();
      if (PM.chars.includes(nv)) {
        // Renaming onto an existing name merges the two characters.
        PM.chars.splice(i, 1);
      } else PM.chars[i] = nv;
      for (const l of PM.lines) if (l.speaker === c) l.speaker = nv;
      pmCommit(snap);
    };
    const count = document.createElement("span"); count.className = "count";
    count.textContent = PM.lines.filter((l) => l.speaker === c).length;
    const del = document.createElement("button"); del.className = "ghost"; del.textContent = "✕"; del.title = "Remove (its lines become unassigned)";
    del.onclick = () => {
      const snap = pmSnapshot();
      PM.chars.splice(i, 1);
      for (const l of PM.lines) if (l.speaker === c) l.speaker = null;
      pmCommit(snap);
    };
    li.append(sw, key, inp, count, del);
    ul.append(li);
  });
}
$("pm-add-char").onclick = () => {
  const v = $("pm-new-char").value.trim();
  if (!v || PM.chars.includes(v)) return;
  const snap = pmSnapshot();
  PM.chars.push(v);
  $("pm-new-char").value = "";
  pmCommit(snap);
};
$("pm-new-char").onkeydown = (e) => { if (e.key === "Enter") $("pm-add-char").click(); };

// ---------- table ----------
function pmRenderTable() {
  const tb = $("pm-rows");
  tb.innerHTML = "";
  for (const l of PM.lines) {
    const tr = document.createElement("tr");
    tr.dataset.k = l._k;
    if (l._k === PM.sel) tr.classList.add("sel");
    const n = document.createElement("td"); n.textContent = String(l.id).padStart(2, "0");
    n.style.borderLeft = `4px solid ${pmColor(l.speaker)}`;
    const who = document.createElement("td");
    const sel = document.createElement("select");
    sel.add(new Option("(nobody)", ""));
    for (const c of PM.chars) sel.add(new Option(c, c));
    sel.value = l.speaker || "";
    sel.onchange = () => { const s = pmSnapshot(); l.speaker = sel.value || null; pmCommit(s); };
    who.append(sel);
    const st = document.createElement("td"); st.textContent = l.flags.includes("not_found") ? "—" : pmShort(l.start);
    const len = document.createElement("td"); len.textContent = l.flags.includes("not_found") ? "—" : `${(l.end - l.start).toFixed(2)} s`;
    const cap = document.createElement("td"); cap.className = "cap";
    const ci = document.createElement("input"); ci.type = "text"; ci.value = l.text || ""; ci.placeholder = "caption (optional)";
    ci.onchange = () => { const s = pmSnapshot(); l.text = ci.value; pmCommit(s); };
    cap.append(ci);
    const fl = document.createElement("td"); fl.className = "flag";
    if (l.flags.length) { fl.textContent = "⚑"; fl.title = l.flags.map((f) => PM_FLAG_TEXT[f] || f).join(", "); }
    tr.append(n, who, st, len, cap, fl);
    tr.onclick = (e) => { if (e.target.tagName === "TD") pmSelect(l._k, true); };
    tb.append(tr);
  }
}

function pmSelect(k, reveal) {
  PM.sel = k;
  const l = pmSelLine();
  for (const tr of $("pm-rows").children) tr.classList.toggle("sel", Number(tr.dataset.k) === k);
  if (l && reveal) {
    const w = pmTimelineWidth();
    if (l.start < PM.scroll || l.end > PM.scroll + w / PM.zoom) PM.scroll = Math.max(0, l.start - 1);
    pmSeek(l.start);
    $("pm-rows").querySelector(`tr[data-k="${k}"]`)?.scrollIntoView({ block: "nearest" });
  }
  pmDraw();
}

function pmRenderAll() {
  pmRenderChars();
  pmRenderTable();
  const flagged = PM.lines.filter((l) => l.flags.length).length;
  $("pm-summary").textContent = PM.lines.length ? `${PM.lines.length} lines · ${PM.chars.length} characters · ${flagged} to check` : "";
  const ready = !!PM.view && PM.lines.some((l) => !l.flags.includes("not_found"));
  $("pm-export").disabled = !ready || !!PM.busy;
  $("pm-install").disabled = !ready || !!PM.busy || !state.status?.game_root_valid;
  $("pm-save").disabled = !PM.view;
  pmDraw();
}

// ---------- timeline ----------
const PM_LEFT = 110, PM_RULER = 20, PM_WAVE = 64, PM_LANE = 34;
const pmCanvas = $("pm-timeline");
const pmCtx = pmCanvas.getContext("2d");
const pmTimelineWidth = () => pmCanvas.clientWidth - PM_LEFT;
const pmX = (t) => PM_LEFT + (t - PM.scroll) * PM.zoom;
const pmT = (x) => PM.scroll + (x - PM_LEFT) / PM.zoom;
const pmLanes = () => [...PM.chars, null];
const pmLaneY = (i) => PM_RULER + PM_WAVE + i * PM_LANE;
function pmLaneOf(y) {
  const i = Math.floor((y - PM_RULER - PM_WAVE) / PM_LANE);
  const lanes = pmLanes();
  return i >= 0 && i < lanes.length ? i : -1;
}
const pmCss = (name) => getComputedStyle(document.documentElement).getPropertyValue(name).trim();

function pmDraw() {
  if (!PM.view || $("pack-view").classList.contains("hidden")) return;
  const dpr = window.devicePixelRatio || 1;
  const lanes = pmLanes();
  const h = Math.max(pmCanvas.parentElement.clientHeight, PM_RULER + PM_WAVE + lanes.length * PM_LANE + 8);
  const w = pmCanvas.parentElement.clientWidth;
  if (pmCanvas.width !== Math.round(w * dpr) || pmCanvas.height !== Math.round(h * dpr)) {
    pmCanvas.width = Math.round(w * dpr); pmCanvas.height = Math.round(h * dpr);
    pmCanvas.style.height = `${h}px`;
  }
  const c = pmCtx;
  c.setTransform(dpr, 0, 0, dpr, 0, 0);
  const text = pmCss("--text"), muted = pmCss("--muted"), line = pmCss("--line"), panel2 = pmCss("--panel-2");
  c.clearRect(0, 0, w, h);
  c.font = "12px Segoe UI, system-ui, sans-serif";
  const dur = PM.view.duration;
  const t0 = PM.scroll, t1 = pmT(w);
  // Ruler
  const step = [0.5, 1, 2, 5, 10, 15, 30, 60].find((s) => s * PM.zoom >= 70) || 60;
  c.fillStyle = muted; c.strokeStyle = line;
  for (let t = Math.floor(t0 / step) * step; t <= t1; t += step) {
    if (t < 0) continue;
    const x = pmX(t);
    c.beginPath(); c.moveTo(x, PM_RULER - 5); c.lineTo(x, h); c.globalAlpha = 0.35; c.stroke(); c.globalAlpha = 1;
    c.fillText(pmShort(t).replace(/\.\d+$/, step < 1 ? ".5" : ""), x + 3, 13);
  }
  // Speech regions + waveform
  c.fillStyle = panel2;
  for (const [a, b] of PM.view.regions) {
    if (b < t0 || a > t1) continue;
    c.fillRect(pmX(a), PM_RULER, (b - a) * PM.zoom, PM_WAVE);
  }
  const mid = PM_RULER + PM_WAVE / 2;
  c.strokeStyle = muted; c.lineWidth = 1;
  c.beginPath();
  const pk = PM.view.peaks;
  const n = pk.length / 2;
  for (let x = PM_LEFT; x < w; x++) {
    const a = Math.floor(pmT(x) * 100), b = Math.max(a + 1, Math.floor(pmT(x + 1) * 100));
    if (a < 0 || a >= n) continue;
    let lo = 0, hi = 0;
    for (let i = a; i < Math.min(b, n); i++) { lo = Math.min(lo, pk[2 * i]); hi = Math.max(hi, pk[2 * i + 1]); }
    c.moveTo(x + 0.5, mid - hi * PM_WAVE * 0.9 - 0.5); c.lineTo(x + 0.5, mid - lo * PM_WAVE * 0.9 + 0.5);
  }
  c.stroke();
  // Lanes
  lanes.forEach((who, i) => {
    const y = pmLaneY(i);
    c.strokeStyle = line; c.beginPath(); c.moveTo(0, y); c.lineTo(w, y); c.stroke();
    c.fillStyle = who === null ? muted : pmColor(who);
    c.font = who === null ? "12px Segoe UI, system-ui, sans-serif" : "600 12px Segoe UI, system-ui, sans-serif";
    const label = who === null ? "Unassigned" : (i < 9 ? `${i + 1} ${who}` : who);
    c.fillText(label.length > 15 ? label.slice(0, 14) + "…" : label, 8, y + PM_LANE / 2 + 4);
  });
  // Blocks
  c.font = "12px Segoe UI, system-ui, sans-serif";
  for (const l of PM.lines) {
    if (l.flags.includes("not_found") || l.end < t0 || l.start > t1) continue;
    const li = l.speaker && PM.chars.includes(l.speaker) ? PM.chars.indexOf(l.speaker) : lanes.length - 1;
    const x = Math.max(pmX(l.start), PM_LEFT - 2), x2 = pmX(l.end);
    const y = pmLaneY(li) + 4, bh = PM_LANE - 8;
    const col = pmColor(l.speaker);
    const sel = l._k === PM.sel;
    c.globalAlpha = sel ? 0.45 : 0.22; c.fillStyle = col;
    pmRound(c, x, y, Math.max(2, x2 - x), bh, 5); c.fill();
    c.globalAlpha = 1; c.lineWidth = sel ? 2.5 : 1.2; c.strokeStyle = l.flags.length && !sel ? pmCss("--warn") : col;
    pmRound(c, x, y, Math.max(2, x2 - x), bh, 5); c.stroke();
    if (sel) { c.fillStyle = col; c.fillRect(x - 1, y + 6, 4, bh - 12); c.fillRect(x2 - 3, y + 6, 4, bh - 12); }
    c.fillStyle = text; c.lineWidth = 1;
    const label = `${String(l.id).padStart(2, "0")}${l.text ? " " + l.text : ""}`;
    c.save(); c.beginPath(); c.rect(x + 4, y, Math.max(0, x2 - x - 8), bh); c.clip();
    c.fillText(label, x + 7, y + bh / 2 + 4); c.restore();
  }
  // Playhead
  const px = pmX(PM.playhead);
  if (px >= PM_LEFT) {
    c.strokeStyle = pmCss("--accent-2") || "#75B8C8"; c.lineWidth = 1.5;
    c.beginPath(); c.moveTo(px, 0); c.lineTo(px, h); c.stroke();
  }
  // End of clip
  const ex = pmX(dur);
  if (ex < w) { c.fillStyle = "rgba(0,0,0,.25)"; c.fillRect(ex, 0, w - ex, h); }
  $("pm-time").textContent = `${pmShort(PM.playhead)} / ${pmShort(dur)}`;
}
function pmRound(c, x, y, w, h, r) {
  c.beginPath(); c.moveTo(x + r, y); c.arcTo(x + w, y, x + w, y + h, r); c.arcTo(x + w, y + h, x, y + h, r);
  c.arcTo(x, y + h, x, y, r); c.arcTo(x, y, x + w, y, r); c.closePath();
}
new ResizeObserver(() => pmDraw()).observe($("pm-timeline").parentElement);

/** The quietest 10 ms frame within ±radius of t (for snapping edges). */
function pmSnap(t, radius = 0.05) {
  const db = PM.view?.db;
  if (!db) return t;
  const lo = Math.max(0, Math.floor((t - radius) * 100)), hi = Math.min(db.length - 1, Math.floor((t + radius) * 100));
  let best = t, bv = Infinity, bd = Infinity;
  for (let i = lo; i <= hi; i++) {
    const c = (i + 0.5) / 100, d = Math.abs(c - t);
    if (db[i] < bv - 0.5 || (Math.abs(db[i] - bv) <= 0.5 && d < bd)) { bv = db[i]; bd = d; best = c; }
  }
  return Math.round(best * 1000) / 1000;
}

function pmHit(x, y) {
  const lanes = pmLanes();
  const li = pmLaneOf(y);
  if (li < 0) return null;
  for (const l of PM.lines) {
    if (l.flags.includes("not_found")) continue;
    const lane = l.speaker && PM.chars.includes(l.speaker) ? PM.chars.indexOf(l.speaker) : lanes.length - 1;
    if (lane !== li) continue;
    const a = pmX(l.start), b = pmX(l.end);
    if (x >= a - 5 && x <= b + 5) {
      const part = x - a < 7 ? "start" : b - x < 7 ? "end" : "move";
      return { l, part };
    }
  }
  return null;
}

let pmDrag = null;
pmCanvas.addEventListener("mousedown", (e) => {
  if (!PM.view) return;
  pmCanvas.focus();
  const r = pmCanvas.getBoundingClientRect();
  const x = e.clientX - r.left, y = e.clientY - r.top;
  const t = Math.max(0, Math.min(PM.view.duration, pmT(x)));
  if (x < PM_LEFT) return;
  if (y < PM_RULER + PM_WAVE) { pmSeek(t); pmDrag = { kind: "seek" }; return; }
  const hit = pmHit(x, y);
  if (hit) {
    pmSelect(hit.l._k);
    pmDrag = { kind: hit.part, l: hit.l, t0: t, a: hit.l.start, b: hit.l.end, who: hit.l.speaker, snap: pmSnapshot(), moved: false };
  } else {
    const li = pmLaneOf(y);
    if (li < 0) return;
    pmDrag = { kind: "create", t0: t, lane: li, snap: pmSnapshot(), l: null };
  }
});
window.addEventListener("mousemove", (e) => {
  if (!pmDrag) return;
  const r = pmCanvas.getBoundingClientRect();
  const x = e.clientX - r.left, y = e.clientY - r.top;
  const dur = PM.view.duration;
  let t = Math.max(0, Math.min(dur, pmT(x)));
  const snap = (v) => (e.altKey ? Math.round(v * 1000) / 1000 : pmSnap(v));
  const d = pmDrag;
  if (d.kind === "seek") { pmSeek(t); return; }
  if (d.kind === "create") {
    if (Math.abs(t - d.t0) * PM.zoom < 6 && !d.l) return;
    if (!d.l) {
      const who = pmLanes()[d.lane];
      d.l = pmKey({ id: 0, start: d.t0, end: d.t0, speaker: who, text: "", confidence: 1, flags: [] });
      PM.lines.push(d.l); PM.sel = d.l._k;
    }
    d.l.start = snap(Math.min(d.t0, t)); d.l.end = snap(Math.max(d.t0, t));
  } else if (d.kind === "start") {
    d.l.start = Math.min(snap(t), d.l.end - 0.1);
  } else if (d.kind === "end") {
    d.l.end = Math.max(snap(t), d.l.start + 0.1);
  } else if (d.kind === "move") {
    const dt = t - d.t0;
    const len = d.b - d.a;
    const a = Math.max(0, Math.min(dur - len, d.a + dt));
    d.l.start = Math.round(a * 1000) / 1000; d.l.end = Math.round((a + len) * 1000) / 1000;
    const li = pmLaneOf(y);
    if (li >= 0) d.l.speaker = pmLanes()[li];
  }
  d.moved = true;
  pmDraw();
});
window.addEventListener("mouseup", () => {
  if (!pmDrag) return;
  const d = pmDrag;
  pmDrag = null;
  if (d.kind === "seek") return;
  if (d.moved && d.l) pmCommit(d.snap);
  else if (d.kind !== "create" && d.l) pmSeek(d.t0);
});
pmCanvas.addEventListener("dblclick", () => pmPlayLine());
pmCanvas.addEventListener("wheel", (e) => {
  if (!PM.view) return;
  e.preventDefault();
  const r = pmCanvas.getBoundingClientRect();
  if (e.ctrlKey) {
    const at = pmT(e.clientX - r.left);
    PM.zoom = Math.max(8, Math.min(800, PM.zoom * (e.deltaY < 0 ? 1.2 : 1 / 1.2)));
    PM.scroll = Math.max(0, at - (e.clientX - r.left - PM_LEFT) / PM.zoom);
  } else {
    const delta = (Math.abs(e.deltaX) > Math.abs(e.deltaY) ? e.deltaX : e.deltaY) / PM.zoom;
    PM.scroll = Math.max(0, Math.min(PM.view.duration - 1, PM.scroll + delta));
  }
  pmDraw();
}, { passive: false });
pmCanvas.addEventListener("mousemove", (e) => {
  if (pmDrag) return;
  const r = pmCanvas.getBoundingClientRect();
  const hit = pmHit(e.clientX - r.left, e.clientY - r.top);
  pmCanvas.style.cursor = hit ? (hit.part === "move" ? "grab" : "ew-resize") : "default";
});
$("pm-zoom-in").onclick = () => { PM.zoom = Math.min(800, PM.zoom * 1.5); pmDraw(); };
$("pm-zoom-out").onclick = () => { PM.zoom = Math.max(8, PM.zoom / 1.5); pmDraw(); };

// ---------- playback ----------
const pmVideo = $("pm-video");
function pmSeek(t) {
  PM.playhead = Math.max(0, Math.min(PM.view?.duration ?? 0, t));
  if (PM.view?.preview && Math.abs(pmVideo.currentTime - PM.playhead) > 0.02) pmVideo.currentTime = PM.playhead;
  pmDraw();
}
function pmTick() {
  if (!pmVideo.paused) {
    PM.playhead = pmVideo.currentTime;
    const w = pmTimelineWidth();
    if (PM.playhead > PM.scroll + (w / PM.zoom) * 0.9) PM.scroll = PM.playhead - (w / PM.zoom) * 0.1;
    pmDraw();
    requestAnimationFrame(pmTick);
  }
}
pmVideo.addEventListener("play", () => { $("pm-play").textContent = "⏸"; requestAnimationFrame(pmTick); });
pmVideo.addEventListener("pause", () => { $("pm-play").textContent = "▶"; });
async function pmPlayPause() {
  if (!PM.view) return;
  pmStopLine();
  if (PM.view.preview) {
    if (pmVideo.paused) pmVideo.play(); else pmVideo.pause();
    return;
  }
  // No preview video: play 30 s of the original audio from the playhead.
  try {
    const url = await invoke("pm_audio", { start: PM.playhead, end: PM.playhead + 30, which: "mix" });
    pmPlayUrl(url, PM.playhead);
  } catch (e) { pmError(e); }
}
function pmStopLine() {
  if (PM.lineAudio) { PM.lineAudio.pause(); PM.lineAudio = null; }
}
function pmPlayUrl(url, from) {
  pmStopLine();
  const a = new Audio(url);
  PM.lineAudio = a;
  const tick = () => {
    if (PM.lineAudio !== a || a.paused) return;
    PM.playhead = from + a.currentTime; pmDraw(); requestAnimationFrame(tick);
  };
  a.addEventListener("play", () => requestAnimationFrame(tick));
  a.play();
}
async function pmPlayLine() {
  const l = pmSelLine();
  if (!l || l.flags.includes("not_found")) return;
  if (!pmVideo.paused) pmVideo.pause();
  try {
    const url = await invoke("pm_audio", { start: l.start, end: l.end, which: "dialogue" });
    pmPlayUrl(url, l.start);
  } catch (e) { pmError(e); }
}
$("pm-play").onclick = pmPlayPause;
$("pm-play-line").onclick = pmPlayLine;

// ---------- editing commands ----------
function pmSplit() {
  const l = pmSelLine() || PM.lines.find((x) => x.start < PM.playhead && x.end > PM.playhead);
  if (!l) return toast("Select a line, then put the playhead where it should split.");
  const at = pmSnap(PM.playhead, 0.15);
  if (at <= l.start + 0.1 || at >= l.end - 0.1) return toast("Move the playhead inside the line to split it.");
  const snap = pmSnapshot();
  const words = (l.text || "").split(/\s+/).filter(Boolean);
  const cut = Math.round(words.length * (at - l.start) / (l.end - l.start));
  const b = pmKey({ ...l, _k: undefined, start: at, text: words.slice(cut).join(" "), flags: [] });
  l.end = at; l.text = words.slice(0, cut).join(" ");
  l.flags = (l.flags || []).filter((f) => f !== "hard_cut");
  PM.lines.push(b);
  pmCommit(snap);
}
function pmMerge() {
  const l = pmSelLine();
  if (!l) return;
  const i = PM.lines.indexOf(l);
  const nx = PM.lines.slice(i + 1).find((x) => !x.flags.includes("not_found"));
  if (!nx) return toast("There's no next line to merge with.");
  const snap = pmSnapshot();
  l.end = Math.max(l.end, nx.end);
  l.text = [l.text, nx.text].filter(Boolean).join(" ");
  PM.lines.splice(PM.lines.indexOf(nx), 1);
  pmCommit(snap);
}
function pmDelete() {
  const l = pmSelLine();
  if (!l) return;
  const snap = pmSnapshot();
  const i = PM.lines.indexOf(l);
  PM.lines.splice(i, 1);
  PM.sel = (PM.lines[i] || PM.lines[i - 1])?._k ?? null;
  pmCommit(snap);
}
function pmAssign(n) {
  const l = pmSelLine();
  if (!l) return;
  const who = n === 0 ? null : PM.chars[n - 1];
  if (n > 0 && !who) return;
  const snap = pmSnapshot();
  l.speaker = who;
  pmCommit(snap);
}
function pmNextFlag() {
  if (!PM.lines.length) return;
  const i = PM.lines.findIndex((l) => l._k === PM.sel);
  for (let k = 1; k <= PM.lines.length; k++) {
    const l = PM.lines[(i + k) % PM.lines.length];
    if (l.flags.length) return pmSelect(l._k, true);
  }
  toast("Nothing left to check.");
}
$("pm-split").onclick = pmSplit;
$("pm-merge").onclick = pmMerge;
$("pm-delete").onclick = pmDelete;
$("pm-next-flag").onclick = pmNextFlag;
$("pm-undo").onclick = pmUndo;
$("pm-redo").onclick = pmRedo;

document.addEventListener("keydown", (e) => {
  if ($("pack-view").classList.contains("hidden") || !PM.view) return;
  const tag = document.activeElement?.tagName;
  if (tag === "INPUT" || tag === "SELECT" || tag === "TEXTAREA" || document.querySelector("dialog[open]")) return;
  const k = e.key.toLowerCase();
  if ((e.ctrlKey || e.metaKey) && k === "z") { e.preventDefault(); return e.shiftKey ? pmRedo() : pmUndo(); }
  if ((e.ctrlKey || e.metaKey) && k === "y") { e.preventDefault(); return pmRedo(); }
  if (e.ctrlKey || e.metaKey || e.altKey) return;
  if (k === " ") { e.preventDefault(); return pmPlayPause(); }
  if (k === "s") return pmSplit();
  if (k === "m") return pmMerge();
  if (k === "l") return pmPlayLine();
  if (k === "n") return pmNextFlag();
  if (k === "delete" || k === "backspace") { e.preventDefault(); return pmDelete(); }
  if (/^[0-9]$/.test(k)) return pmAssign(Number(k));
  if (k === "arrowdown" || k === "arrowup") {
    e.preventDefault();
    const i = PM.lines.findIndex((l) => l._k === PM.sel);
    const j = Math.max(0, Math.min(PM.lines.length - 1, i + (k === "arrowdown" ? 1 : -1)));
    if (PM.lines[j]) pmSelect(PM.lines[j]._k, true);
  }
});

// ---------- export / projects ----------
function pmLinesForRust() {
  return PM.lines.map(({ _k, ...l }) => l);
}
async function pmExport(outParent) {
  const title = $("pm-title").value.trim() || "My pack";
  const unassigned = PM.lines.filter((l) => !l.speaker && !l.flags.includes("not_found")).length;
  if (unassigned && !(await dialog.ask(`${unassigned} line${unassigned > 1 ? "s have" : " has"} no character. Players won't be able to choose to dub ${unassigned > 1 ? "them" : "it"}. Export anyway?`, { title: "Some lines have no character", okLabel: "Export anyway", cancelLabel: "Go back" }))) return;
  pmSetBusy("pm-export");
  pmError(null);
  show($("pm-done"), false);
  try {
    const lines = await invoke("pm_check_lines", { lines: pmLinesForRust() });
    const res = await invoke("pm_export", { args: { lines, title, height: Number($("pm-height").value), normalize: $("pm-normalize").checked, out_parent: outParent } });
    PM.lastFolder = res.folder;
    $("pm-done-text").textContent = `✔ ${res.lines} lines written to ${res.folder}`;
    const ul = $("pm-done-warnings"); ul.innerHTML = "";
    for (const w of res.warnings.slice(0, 6)) { const li = document.createElement("li"); li.textContent = w; ul.append(li); }
    if (res.warnings.length > 6) { const li = document.createElement("li"); li.textContent = `…and ${res.warnings.length - 6} more.`; ul.append(li); }
    show($("pm-done"), true);
  } catch (e) {
    if (errText(e) !== "cancelled") pmError(e); else toast("Cancelled");
  } finally { pmSetBusy(null); }
}
$("pm-export").onclick = async () => {
  const p = await dialog.open({ directory: true, title: "Where should the pack folder go?" });
  if (p) pmExport(p);
};
$("pm-install").onclick = async () => {
  const ok = await dialog.ask("This adds a new pack folder to the game's packs_voice folder. Existing packs are never changed or overwritten.", { title: "Install into The Choicer Voicer?", okLabel: "Install", cancelLabel: "Cancel" });
  if (ok) pmExport(null);
};
$("pm-reveal").onclick = () => PM.lastFolder && invoke("reveal_path", { path: PM.lastFolder });
$("pm-cancel").onclick = () => invoke("cancel");

$("pm-save").onclick = async () => {
  const name = ($("pm-title").value.trim() || "pack").replace(/[<>:"/\\|?*]/g, "_");
  const p = await dialog.save({ title: "Save pack project", defaultPath: `${name}.cspack.json`, filters: [{ name: "Pack project", extensions: ["json"] }] });
  if (!p) return;
  try {
    await invoke("pm_save_project", { path: p, project: {
      version: 1, title: $("pm-title").value.trim(), source: PM.source, start: PM.start, end: PM.end,
      dialogue: PM.dialogue, characters: PM.chars, lines: pmLinesForRust(), text_file: PM.textPath,
    } });
    toast("Project saved.");
  } catch (e) { pmError(e); }
};
$("pm-open").onclick = async () => {
  const p = await dialog.open({ title: "Open a pack project", multiple: false, filters: [{ name: "Pack project", extensions: ["json"] }] });
  if (!p) return;
  try {
    const pr = await invoke("pm_load_project", { path: p });
    await pmPickSource(pr.source);
    $("pm-start").value = timecode(pr.start);
    $("pm-end").value = timecode(pr.end);
    $("pm-dialogue").value = pr.dialogue;
    $("pm-title").value = pr.title;
    if (pr.text_file) { PM.textPath = pr.text_file; $("pm-text").value = pr.text_file; show($("pm-clear-text"), true); }
    PM.chars = pr.characters;
    PM.lines = pr.lines.map(pmKey);
    PM.undo = []; PM.redo = [];
    await pmPrepare(true);
    pmCommit();
  } catch (e) { pmError(e); }
};

// ---------- busy / progress ----------
function pmSetBusy(kind) {
  PM.busy = kind;
  for (const id of ["pm-prepare", "pm-export", "pm-install", "pm-open", "pm-pick-source", "pm-build"]) $(id).disabled = !!kind;
  show($("pm-progress"), !!kind);
  show($("pm-cancel"), !!kind);
  if (kind) {
    const card = kind === "pm-export" ? $("pm-export").closest(".card") : $("pm-prepare").closest(".card");
    card.append($("pm-progress"), $("pm-cancel"));
    pmProgress({ fraction: 0, stage: kind === "pm-export" ? "Starting…" : "Reading…" });
  } else {
    $("pm-build").disabled = !PM.view;
    pmRenderAll();
  }
}
function pmProgress(p) {
  $("pm-progress-bar").style.width = `${Math.round(p.fraction * 100)}%`;
  $("pm-progress-text").textContent = `${p.stage} ${Math.round(p.fraction * 100)}%`;
}
listen("progress", (e) => {
  const p = e.payload;
  if (PM.busy && p.task === PM.busy) pmProgress(p);
});
function pmError(e) {
  const el = $("pm-error");
  if (!e) { show(el, false); return; }
  el.textContent = errText(e);
  show(el, true);
}
function pmWarnings(ws) {
  const ul = $("pm-warnings"); ul.innerHTML = "";
  for (const w of ws || []) { const li = document.createElement("li"); li.textContent = w; ul.append(li); }
}
