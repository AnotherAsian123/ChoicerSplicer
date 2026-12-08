// Choicer Splicer UI. Plain JS, no build step: talks to Rust through window.__TAURI__.
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const dialog = window.__TAURI__.dialog;

const $ = (id) => document.getElementById(id);
const show = (el, on = true) => el.classList.toggle("hidden", !on);

const state = {
  status: null,
  sessions: [],
  current: null,        // selected session
  sourceKind: "pack_video",
  sourcePath: null,
  sourceInfo: null,
  match: null,          // { offset, ratio, start, end, confidence, warnings }
  busy: null,           // "find" | "render" | null
  lastOutput: null,
  recalled: null,       // what was last used for the selected dub's pack (files + line-up)
};

// ---------- utilities ----------
function toast(msg, ms = 2600) {
  const t = $("toast");
  t.textContent = msg;
  show(t);
  clearTimeout(toast._t);
  toast._t = setTimeout(() => show(t, false), ms);
}

function timecode(s) {
  const neg = s < 0;
  let ms = Math.round(Math.abs(s) * 1000);
  const h = Math.floor(ms / 3600000); ms %= 3600000;
  const m = Math.floor(ms / 60000); ms %= 60000;
  const sec = Math.floor(ms / 1000); ms %= 1000;
  const p = (n, w = 2) => String(n).padStart(w, "0");
  return `${neg ? "-" : ""}${p(h)}:${p(m)}:${p(sec)}.${p(ms, 3)}`;
}

/** Parses "1:12:03", "72:03.5", "4323" into seconds. */
function parseTime(str) {
  if (!str || !str.trim()) return null;
  const parts = str.trim().split(":").map(Number);
  if (parts.some((n) => Number.isNaN(n))) return NaN;
  return parts.reduce((acc, n) => acc * 60 + n, 0);
}

function errText(e) {
  return typeof e === "string" ? e : (e && e.message) || String(e);
}

function fileName(p) {
  return p ? p.split(/[\\/]/).pop() : "";
}

// ---------- status / ffmpeg ----------
async function refreshStatus() {
  state.status = await invoke("get_status");
  const s = state.status;
  const pill = $("ffmpeg-pill");
  if (s.ffmpeg) {
    pill.textContent = `ffmpeg ${s.ffmpeg.version.split("-")[0]}`;
    pill.className = "pill ok";
  } else {
    pill.textContent = "ffmpeg not found";
    pill.className = "pill bad";
  }
  const hw = $("hw-encoder");
  const chosen = hw.value;
  hw.length = 1;
  for (const enc of s.ffmpeg?.hw_encoders ?? []) {
    const label = { h264_nvenc: "NVIDIA (NVENC)", h264_qsv: "Intel (Quick Sync)", h264_amf: "AMD (AMF)" }[enc] || enc;
    hw.add(new Option(label, enc));
  }
  if ([...hw.options].some((o) => o.value === chosen)) hw.value = chosen;
  return s;
}

function openFfmpegDialog() {
  const s = state.status;
  $("ffmpeg-current").textContent = s?.ffmpeg
    ? `Currently using ${s.ffmpeg.ffmpeg} (version ${s.ffmpeg.version}).`
    : "ffmpeg wasn't found on this PC.";
  show($("ff-install"), !!s?.windows);
  $("ff-msg").textContent = "";
  $("ffmpeg-dialog").showModal();
}

$("ffmpeg-pill").onclick = openFfmpegDialog;
$("ff-link").onclick = (e) => { e.preventDefault(); invoke("open_url", { url: "https://www.gyan.dev/ffmpeg/builds/" }); };
$("ff-recheck").onclick = async () => {
  await invoke("set_ffmpeg_path", { path: null });
  const s = await refreshStatus();
  $("ff-msg").textContent = s.ffmpeg ? "✔ Found it!" : "Still not found. Try restarting Choicer Splicer after installing.";
  if (s.ffmpeg) setTimeout(() => $("ffmpeg-dialog").close(), 700);
};
$("ff-browse").onclick = async () => {
  const p = await dialog.open({ title: "Find ffmpeg.exe", multiple: false, filters: [{ name: "ffmpeg", extensions: ["exe", "*"] }] });
  if (!p) return;
  try {
    await invoke("set_ffmpeg_path", { path: p });
    await refreshStatus();
    $("ff-msg").textContent = "✔ ffmpeg is ready.";
    setTimeout(() => $("ffmpeg-dialog").close(), 700);
  } catch (e) { $("ff-msg").textContent = errText(e); }
};
$("ff-install").onclick = async () => {
  const ok = await dialog.ask(
    "This runs 'winget install Gyan.FFmpeg' to download ffmpeg from the official winget source. It can take a minute or two.",
    { title: "Install ffmpeg?", kind: "info", okLabel: "Install", cancelLabel: "Not now" }
  );
  if (!ok) return;
  const btn = $("ff-install");
  btn.disabled = true;
  $("ff-msg").textContent = "Installing… a Windows prompt may appear.";
  try {
    await invoke("install_ffmpeg");
    await refreshStatus();
    $("ff-msg").textContent = "✔ ffmpeg installed and ready.";
    setTimeout(() => $("ffmpeg-dialog").close(), 900);
  } catch (e) {
    $("ff-msg").textContent = errText(e);
  } finally { btn.disabled = false; }
};

// ---------- settings ----------
function fillSettings() {
  const s = state.status;
  $("set-game").value = s.game_root || "";
  $("set-out").value = s.output_dir || "";
  $("set-ff").value = s.ffmpeg?.ffmpeg || "not found";
  $("set-about").textContent = `Choicer Splicer ${s.version}${s.portable ? " · portable mode (settings kept beside the app)" : ""} · MIT licence`;
  $("set-remember").textContent = s.remembers
    ? "Your last render's choices, files and save folder are remembered and used as the starting point next time."
    : "Nothing remembered yet. Your choices are saved each time you render.";
  $("set-forget").disabled = !s.remembers;
  $("set-msg").textContent = "";
}
$("open-settings").onclick = async () => {
  try { await refreshStatus(); } catch { /* show what we have */ }
  fillSettings();
  $("settings-dialog").showModal();
};
$("set-forget").onclick = async () => {
  try {
    await invoke("forget_remembered");
    state.recalled = null;
    resetChoices();
    await refreshStatus(); fillSettings();
    toast("Forgot your last render settings");
  } catch (e) { $("set-msg").textContent = errText(e); }
};
$("set-game-pick").onclick = async () => {
  const p = await dialog.open({ directory: true, title: "Choose The Choicer Voicer's game folder" });
  if (!p) return;
  try {
    await invoke("set_game_root", { path: p });
    await refreshStatus(); fillSettings(); await loadSessions();
  } catch (e) { $("set-msg").textContent = errText(e); }
};
$("set-out-pick").onclick = async () => {
  const p = await dialog.open({ directory: true, title: "Where should finished videos go?" });
  if (!p) return;
  try {
    await invoke("set_output_dir", { path: p });
    await refreshStatus(); fillSettings(); await suggestOutput();
  } catch (e) { $("set-msg").textContent = errText(e); }
};
$("set-ff-pick").onclick = () => { $("settings-dialog").close(); openFfmpegDialog(); };

// ---------- remembered settings ----------
// The app remembers the choices from your last render (see src-tauri/src/remember.rs) and
// starts with them. Values it doesn't recognise any more are simply skipped.
function setRadio(name, value) {
  const r = [...document.querySelectorAll(`input[name="${name}"]`)].find((x) => x.value === value);
  if (!r || r.disabled) return;
  r.checked = true;
  r.dispatchEvent(new Event("change"));
}
function setSelect(id, value) {
  const el = $(id);
  if (value == null || ![...el.options].some((o) => o.value === String(value))) return;
  el.value = String(value);
  el.dispatchEvent(new Event("change"));
}
function setRange(id, value) {
  if (typeof value !== "number" || !Number.isFinite(value)) return;
  $(id).value = String(value);
  $(id).dispatchEvent(new Event("input"));
}

async function restoreLast() {
  let last;
  try { last = await invoke("recall_last"); } catch { return; }
  if (!last) return;
  if (last.source_kind) setRadio("source", last.source_kind);
  if (last.preset) setRadio("preset", last.preset);
  setSelect("backing", last.backing);
  if (last.max_height != null) setSelect("max-height", last.max_height === 0 ? "" : last.max_height);
  setSelect("hw-encoder", last.hw_encoder);
  setRange("duck", last.duck_db);
  setRange("dub-gain", last.dub_gain_db);
  setRange("bg-gain", last.backing_gain_db);
}

/** Puts every choice back to how the app ships. */
function resetChoices() {
  for (const name of ["source", "preset"]) {
    const r = [...document.querySelectorAll(`input[name="${name}"]`)].find((x) => x.defaultChecked);
    if (r) setRadio(name, r.value);
  }
  for (const id of ["backing", "max-height", "hw-encoder"]) {
    const el = $(id);
    const def = [...el.options].find((o) => o.defaultSelected) ?? el.options[0];
    setSelect(id, def.value);
  }
  for (const id of ["duck", "dub-gain", "bg-gain"]) setRange(id, Number($(id).defaultValue));
}

/** Brings back the line-up from last time if the chosen video is the file it was made for. */
function restoreRecalledMatch() {
  const rec = state.recalled;
  const a = rec?.alignment;
  if (!a || state.match || state.sourceKind === "pack_video" || state.sourcePath !== rec.source_path) return;
  state.match = {
    offset: a.offset, ratio: a.ratio, start: a.start, end: a.end, confidence: a.confidence,
    warnings: ["Lined up the last time you used this file. Press Find again if it looks off."],
  };
  $("offset").value = a.offset.toFixed(3);
}

/** Keeps the current line-up (including fine-tuning) as this dub's recalled one. */
function keepMatchLocally() {
  const m = state.match;
  if (!m || !state.sourcePath) return;
  state.recalled = {
    ...(state.recalled ?? {}),
    source_path: state.sourcePath,
    alignment: { offset: m.offset, ratio: m.ratio, start: m.start, end: m.end, confidence: m.confidence },
  };
}

/** Fills in the video, background file and line-up last used for this dub's pack. */
async function recallPack(s) {
  state.recalled = null;
  let rec = null;
  try { rec = await invoke("recall_pack", { packRel: s.pack_rel }); } catch { return; }
  if (!rec || state.current?.id !== s.id) return;
  state.recalled = rec;
  if (rec.custom_backing_path) $("custom-bg-path").value = rec.custom_backing_path;
  if (rec.source_path && rec.source_path !== state.sourcePath) await useSource(rec.source_path);
  if (rec.source_kind && rec.source_kind !== state.sourceKind) setRadio("source", rec.source_kind);
  restoreRecalledMatch();
}

// ---------- sessions ----------
const STATUS_TEXT = {
  ready: ["Ready to render", "ok"],
  pack_missing: ["The voice pack for this dub isn't installed", "warn"],
  video_missing: ["The voice pack has no dub_video", "warn"],
  no_timings: ["The pack has no line timings, so lines can't be placed", "warn"],
};

async function loadSessions() {
  const list = $("sessions");
  list.innerHTML = "";
  const empty = $("sessions-empty");
  if (!state.status.game_root_valid) {
    empty.innerHTML = "Couldn't find The Choicer Voicer's game folder. Open <b>Settings</b> and choose it.";
    show(empty);
    return;
  }
  try {
    state.sessions = await invoke("list_sessions");
  } catch (e) {
    empty.textContent = errText(e); show(empty); return;
  }
  show(empty, state.sessions.length === 0);
  empty.textContent = "No saved dubs yet. Record one in Dub Mode, then press Rescan.";
  renderSessionList();
}

function renderSessionList() {
  const q = $("search").value.trim().toLowerCase();
  const list = $("sessions");
  list.innerHTML = "";
  for (const s of state.sessions) {
    if (q && !`${s.title} ${s.pack_rel}`.toLowerCase().includes(q)) continue;
    const li = document.createElement("li");
    if (state.current?.id === s.id) li.classList.add("active");
    const t = document.createElement("div");
    t.className = "t"; t.textContent = s.title;
    const sub = document.createElement("div");
    sub.className = "s";
    sub.append(`${s.recorded_at ?? "?"} · ${s.lines.length} lines`);
    if (s.status !== "ready") {
      const b = document.createElement("span");
      b.className = "badge warn"; b.textContent = s.status === "pack_missing" ? "pack missing" : "needs attention";
      sub.append(b);
    }
    li.append(t, sub);
    li.onclick = () => selectSession(s);
    list.append(li);
  }
}
$("search").oninput = renderSessionList;
$("refresh").onclick = async () => { await refreshStatus(); await loadSessions(); toast("Rescanned your dubs"); };

async function selectSession(s) {
  state.current = s;
  state.match = null;
  renderSessionList();
  show($("placeholder"), false);
  show($("detail-body"));
  show($("done"), false); show($("render-error"), false);
  $("scene-title").textContent = s.title;
  const timed = s.lines.filter((l) => l.timestamps.length).length;
  $("scene-sub").textContent = `Recorded ${s.recorded_at ?? "(unknown date)"} · ${s.lines.length} lines (${timed} with timings)${s.pack?.backing ? " · pack has a backing track" : ""}`;
  const [txt, cls] = STATUS_TEXT[s.status] ?? ["", ""];
  const st = $("scene-status");
  st.textContent = txt; st.className = `status ${cls}`;
  $("lines-summary").textContent = `Lines (${s.lines.length})`;
  const tb = $("lines-body");
  tb.innerHTML = "";
  for (const l of s.lines) {
    const tr = document.createElement("tr");
    for (const v of [l.key, l.character ?? "", l.timestamps.length ? l.timestamps.map((t) => timecode(t).slice(3)).join(", ") : "-"]) {
      const td = document.createElement("td"); td.textContent = v; tr.append(td);
    }
    tb.append(tr);
  }
  $("thumb").removeAttribute("src");
  if (s.pack?.video && state.status.ffmpeg) {
    invoke("thumbnail", { path: s.pack.video, at: 3.0 }).then((u) => { if (state.current?.id === s.id) $("thumb").src = u; }).catch(() => {});
  }
  await recallPack(s);
  if (state.current?.id !== s.id) return;
  updateMatchUI();
  updatePresetAvailability();
  await suggestOutput();
}

// ---------- source ----------
document.querySelectorAll('input[name="source"]').forEach((r) =>
  r.addEventListener("change", () => {
    state.sourceKind = r.value;
    state.match = null;
    restoreRecalledMatch();
    show($("own-source"), r.value !== "pack_video");
    show($("hint-row"), r.value === "film");
    $("find-scene").textContent = r.value === "film" ? "🔍 Find the scene" : "🎯 Line up my clip";
    updateMatchUI();
    updatePresetAvailability();
    updateAiPanel();
    suggestOutput();
  })
);

$("pick-source").onclick = async () => {
  const p = await dialog.open({
    title: state.sourceKind === "film" ? "Choose your film or episode" : "Choose your cut clip",
    filters: [{ name: "Video", extensions: ["mkv", "mp4", "m4v", "mov", "avi", "webm", "ts", "m2ts", "wmv", "ogv"] }, { name: "All files", extensions: ["*"] }],
  });
  if (!p) return;
  await useSource(p);
};

async function useSource(p) {
  state.sourcePath = p;
  state.sourceInfo = null;
  state.match = null;
  restoreRecalledMatch();
  $("source-path").value = p;
  $("source-info").textContent = "Reading file…";
  updateMatchUI();
  try {
    const i = await invoke("probe_media", { path: p });
    state.sourceInfo = i;
    updateAiPanel();
    const bits = [];
    if (i.width && i.height) bits.push(`${i.width}×${i.height}`);
    if (i.fps) bits.push(`${i.fps.toFixed(3)} fps`);
    if (i.video_codec) bits.push(i.video_codec);
    if (i.duration) bits.push(timecode(i.duration).replace(/\.\d+$/, ""));
    if (i.audio_channels) bits.push(i.audio_channels >= 6 ? `${i.audio_layout ?? i.audio_channels + "ch"} audio (voices can be removed ✔)` : `${i.audio_channels}-channel audio`);
    $("source-info").textContent = bits.join(" · ");
  } catch (e) { $("source-info").textContent = errText(e); }
  updatePresetAvailability();
}

$("find-scene").onclick = async () => {
  if (!state.current || !state.sourcePath) return toast("Choose your video file first.");
  const hint = state.sourceKind === "film" ? parseTime($("hint").value) : null;
  if (Number.isNaN(hint)) return toast("Use a time like 1:12:00 for the hint.");
  setBusy("find");
  $("find-note").textContent = "";
  try {
    const m = await invoke("find_scene", { sessionId: state.current.id, sourcePath: state.sourcePath, hint });
    state.match = m;
    keepMatchLocally();
    $("offset").value = m.offset.toFixed(3);
    updateMatchUI();
    toast(m.confidence > 0.5 ? "Found it! 🎯" : "Found a likely match. Please check it.");
  } catch (e) {
    $("find-note").textContent = errText(e);
  } finally { setBusy(null); }
};

function frameLen() {
  return 1 / (state.sourceInfo?.fps || 24000 / 1001);
}
document.querySelectorAll("[data-nudge]").forEach((b) =>
  b.addEventListener("click", () => {
    if (!state.match) return;
    const v = b.dataset.nudge;
    const d = v.endsWith("f") ? parseFloat(v) * frameLen() : parseFloat(v);
    setOffset(state.match.offset + d);
  })
);
$("offset").addEventListener("change", () => {
  const v = parseFloat($("offset").value);
  if (state.match && !Number.isNaN(v)) setOffset(v);
});
function setOffset(v) {
  const len = state.match.end - state.match.offset;
  state.match.offset = v;
  state.match.start = Math.max(0, v);
  state.match.end = v + len;
  keepMatchLocally();
  $("offset").value = v.toFixed(3);
  updateMatchUI();
}

function updateMatchUI() {
  const m = state.match;
  show($("match"), !!m);
  if (!m) return;
  $("tc-start").textContent = timecode(m.start);
  $("tc-end").textContent = timecode(m.end);
  const pct = Math.round(m.confidence * 100);
  $("tc-conf").textContent = `${pct}% ${pct >= 50 ? "✔" : "⚠"}`;
  const ul = $("match-warnings");
  ul.innerHTML = "";
  for (const w of m.warnings) { const li = document.createElement("li"); li.textContent = w; ul.append(li); }
}

$("copy-tc").onclick = async () => {
  const m = state.match;
  if (!m) return;
  const text = `Start ${timecode(m.start)}  End ${timecode(m.end)}  (${(m.end - m.start).toFixed(3)} s)`;
  await navigator.clipboard.writeText(text);
  toast("Timestamps copied");
};

// ---------- presets ----------
function selectedPreset() {
  return document.querySelector('input[name="preset"]:checked').value;
}
function updatePresetAvailability() {
  const archive = document.querySelector('input[name="preset"][value="archive"]');
  const x264 = state.status?.ffmpeg?.has_libx264 ?? true;
  const film = state.sourceKind === "film";
  archive.disabled = film;
  document.querySelector('input[name="preset"][value="lossless"]').disabled = !x264;
  if (archive.disabled && archive.checked) document.querySelector('input[name="preset"][value="youtube"]').checked = true;
  const notes = [];
  if (film) notes.push("Archive can't cut a scene out of a whole film (it never re-encodes). Pick Lossless or YouTube, or cut the clip yourself and use My clip.");
  if (!x264) notes.push("Your ffmpeg has no libx264, so only Archive (and hardware encoders) are available. The full build from 'winget install Gyan.FFmpeg' includes it.");
  if (state.sourceKind === "pre_cut_clip" && selectedPreset() === "archive") notes.push("Archive keeps your whole clip untouched and moves the dub to match it.");
  $("preset-note").textContent = notes.join(" ");
}
document.querySelectorAll('input[name="preset"]').forEach((r) => r.addEventListener("change", () => { updatePresetAvailability(); suggestOutput(); }));

for (const [id, out] of [["dub-gain", "dub-gain-val"], ["bg-gain", "bg-gain-val"]]) {
  $(id).oninput = () => ($(out).textContent = `${$(id).value} dB`);
}
$("duck").oninput = () => ($("duck-val").textContent = Number($("duck").value) === 0 ? "Off" : `${$("duck").value} dB`);
$("backing").onchange = () => {
  show($("custom-bg"), $("backing").value === "custom");
  updateAiPanel();
};

// ---------- AI voice removal ----------
const ai = { status: null };
const isAi = () => $("backing").value.startsWith("ai_");

async function refreshAi() {
  try { ai.status = await invoke("ai_status"); } catch { ai.status = null; }
  renderAi();
}

function renderAi() {
  const st = ai.status;
  if (!st) return;
  $("ai-gpu").checked = st.gpu;
  const box = $("ai-models");
  box.innerHTML = "";
  for (const m of st.models) {
    const card = document.createElement("label");
    card.className = "ai-model";
    card.title = `${m.credit}\nLicence: ${m.licence}`;
    const radio = document.createElement("input");
    radio.type = "radio"; radio.name = "ai-model"; radio.value = m.id; radio.checked = m.id === st.selected;
    radio.onchange = () => selectAi();
    const name = document.createElement("b"); name.textContent = m.name;
    const blurb = document.createElement("small"); blurb.textContent = m.blurb;
    const row = document.createElement("div"); row.className = "ai-row";
    const badge = document.createElement("span");
    badge.className = "badge" + (m.installed ? " ok" : "");
    badge.textContent = m.installed ? "Downloaded" : `About ${m.approx_mb} MB`;
    const btn = document.createElement("button");
    btn.className = m.installed ? "ghost" : "secondary";
    btn.textContent = m.installed ? "Remove" : "Download";
    btn.onclick = (e) => { e.preventDefault(); m.installed ? removeAi(m) : downloadAi(m); };
    row.append(badge, btn);
    card.append(radio, name, blurb, row);
    box.append(card);
  }
  $("ai-cache").textContent = st.cache_mb > 0.5
    ? `Kept results use ${st.cache_mb.toFixed(0)} MB.`
    : "";
  if (st.cache_mb > 0.5) {
    const clear = document.createElement("a");
    clear.href = "#"; clear.textContent = " Clear them";
    clear.onclick = async (e) => { e.preventDefault(); ai.status = await invoke("ai_clear_cache"); renderAi(); };
    $("ai-cache").append(clear);
  }
  updateAiPanel();
}

function selectedAiModel() {
  return document.querySelector('input[name="ai-model"]:checked')?.value ?? ai.status?.selected ?? "tiger-dnr";
}

async function selectAi() {
  try { ai.status = await invoke("ai_select", { model: selectedAiModel(), gpu: $("ai-gpu").checked }); } catch { /* ignore */ }
  renderAi();
}
$("ai-gpu").onchange = selectAi;
$("ai-cancel").onclick = () => invoke("cancel");

function updateAiPanel() {
  show($("ai-panel"), isAi());
  const ch = state.sourceKind === "pack_video" ? 2 : (state.sourceInfo?.audio_channels ?? 0);
  const notes = {
    ai_voices: "The AI listens to the scene's audio and takes the original voices out, keeping the music and sound effects.",
    ai_centre: ch && ch !== 6 && ch !== 8
      ? `Your video has ${ch} audio channels, so this needs a 5.1 or 7.1 source. Use "Remove voices with AI" instead.`
      : "Best for 5.1/7.1 films: the AI cleans only the centre channel, where the dialogue is, and every other channel is kept untouched.",
  };
  $("ai-mode-note").textContent = notes[$("backing").value] ?? "";
}

async function downloadAi(m) {
  if (state.busy) return toast("Wait for the current job to finish first.");
  state.busy = "ai-download";
  show($("ai-progress")); show($("ai-cancel"));
  setAiProgress(0, "Starting download…");
  try {
    ai.status = await invoke("ai_download", { model: m.id });
    toast(`${m.name} is ready.`);
  } catch (e) {
    const msg = errText(e);
    toast(msg === "cancelled" ? "Download cancelled" : `Download failed: ${msg}`, 5000);
    await refreshAi();
  } finally {
    state.busy = null;
    show($("ai-progress"), false); show($("ai-cancel"), false);
    renderAi();
  }
}

async function removeAi(m) {
  try { ai.status = await invoke("ai_remove", { model: m.id }); renderAi(); }
  catch (e) { toast(errText(e)); }
}

function setAiProgress(f, text) {
  $("ai-progress-bar").style.width = `${Math.round(f * 100)}%`;
  $("ai-progress-text").textContent = text;
}
$("pick-custom-bg").onclick = async () => {
  const p = await dialog.open({
    title: "Choose your background audio (voices removed)",
    filters: [{ name: "Audio or video", extensions: ["wav", "flac", "mp3", "m4a", "aac", "ogg", "opus", "mka", "mkv", "mp4", "mov", "webm"] }, { name: "All files", extensions: ["*"] }],
  });
  if (p) $("custom-bg-path").value = p;
};

// ---------- output ----------
async function suggestOutput() {
  if (!state.current) return;
  try {
    const suffix = { archive: "", lossless: "lossless", youtube: "YouTube" }[selectedPreset()];
    $("output-path").value = await invoke("suggest_output", { sessionId: state.current.id, preset: selectedPreset(), suffix });
  } catch { /* ignore */ }
}
$("pick-output").onclick = async () => {
  const ext = selectedPreset() === "youtube" ? "mp4" : "mkv";
  const p = await dialog.save({ defaultPath: $("output-path").value, filters: [{ name: ext.toUpperCase(), extensions: [ext] }] });
  if (p) $("output-path").value = p;
};

// ---------- render ----------
$("render").onclick = async () => {
  const s = state.current;
  if (!s) return;
  if (!state.status.ffmpeg) return openFfmpegDialog();
  if (s.status !== "ready") return toast(STATUS_TEXT[s.status]?.[0] ?? "This dub can't be rendered yet.");
  if (state.sourceKind !== "pack_video") {
    if (!state.sourcePath) return toast("Choose your video file first.");
    if (!state.match) return toast("Press 'Find the scene' first so the dub lines up.");
  }
  if ($("backing").value === "custom" && !$("custom-bg-path").value) return toast("Choose your background file first (More options).");
  if (isAi()) {
    const m = ai.status?.models.find((x) => x.id === selectedAiModel());
    if (m && !m.installed) return toast(`Download ${m.name} first (More options).`, 4000);
  }
  show($("done"), false); show($("render-error"), false);
  setBusy("render");
  try {
    const r = await invoke("start_render", {
      args: {
        session_id: s.id,
        source_kind: state.sourceKind,
        source_path: state.sourceKind === "pack_video" ? null : state.sourcePath,
        offset: state.match?.offset ?? 0,
        ratio: state.match?.ratio ?? 1,
        preset: selectedPreset(),
        backing: $("backing").value,
        output_path: $("output-path").value,
        max_height: $("max-height").value ? Number($("max-height").value) : null,
        hw_encoder: $("hw-encoder").value || null,
        dub_gain_db: Number($("dub-gain").value),
        backing_gain_db: Number($("bg-gain").value),
        duck_db: Number($("duck").value),
        custom_backing_path: $("backing").value === "custom" ? $("custom-bg-path").value : null,
        ai_model: isAi() ? selectedAiModel() : null,
        ai_gpu: $("ai-gpu").checked,
        match_start: state.match?.start ?? null,
        match_end: state.match?.end ?? null,
        match_confidence: state.match?.confidence ?? null,
      },
    });
    state.lastOutput = r.output;
    $("done-text").textContent = `✔ Done in ${r.seconds.toFixed(1)} s: ${fileName(r.output)}`;
    const ul = $("done-warnings");
    ul.innerHTML = "";
    for (const w of r.warnings) { const li = document.createElement("li"); li.textContent = w; ul.append(li); }
    show($("done"));
    $("done").scrollIntoView({ behavior: "smooth", block: "nearest" });
    await refreshStatus();
    await suggestOutput();
  } catch (e) {
    const msg = errText(e);
    if (msg !== "cancelled") {
      $("render-error").textContent = msg;
      show($("render-error"));
      $("render-error").scrollIntoView({ behavior: "smooth", block: "nearest" });
    }
    else toast("Cancelled");
  } finally { setBusy(null); }
};
$("cancel").onclick = () => invoke("cancel");
$("open-output").onclick = () => state.lastOutput && invoke("open_path", { path: state.lastOutput });
$("reveal-output").onclick = () => state.lastOutput && invoke("reveal_path", { path: state.lastOutput });

function setBusy(kind) {
  state.busy = kind;
  for (const id of ["render", "find-scene", "pick-source", "refresh"]) $(id).disabled = !!kind;
  show($("cancel"), !!kind);
  show($("progress"), !!kind);
  if (kind === "find") { show($("progress"), true); $("find-scene").after($("cancel")); }
  else { $("render").after($("cancel")); }
  if (kind === "find") $("find-scene").parentElement.after($("progress"));
  else if (kind === "render") $("render").parentElement.after($("progress"));
  setProgress(0, kind === "find" ? "Starting…" : "Preparing…");
}
function setProgress(f, text) {
  $("progress-bar").style.width = `${Math.round(f * 100)}%`;
  $("progress-text").textContent = `${text} ${Math.round(f * 100)}%`;
}
listen("progress", (e) => {
  const p = e.payload;
  if (p.task === "ai-download") return setAiProgress(p.fraction, p.stage);
  if (state.busy === p.task) setProgress(p.fraction, p.stage);
});

// ---------- boot ----------
(async function boot() {
  const s = await refreshStatus();
  await refreshAi();
  await restoreLast();
  await loadSessions();
  if (!s.ffmpeg) openFfmpegDialog();
})();
