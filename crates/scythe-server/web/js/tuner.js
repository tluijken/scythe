// The tuner on a phone or the stage tablet: the project's ScyTunes (a ReaTune with correction
// off on an input track), the note big enough to read at arm's length on a dark stage, a cents
// needle with the in-tune zone, and the frequency.

import { html, useCallback, useEffect, useRef, useState } from "../vendor/preact-htm.js";
import { IN_TUNE_CENTS, inTune, needlePosition, pickTuner, splitNote, tunerKey, tunerLabel } from "./domains.js";
import { Icon, IconButton, Modal } from "./ui.js";

const PICK_KEY = "scythe.tuner";
// The server sends the tuners for 5 s after each watching read.
const WATCH_MS = 2000;
// A plucked note fades; its last reading stays this long before the tuner shows none.
const HOLD_MS = 1200;

function remembered() {
  try {
    return localStorage.getItem(PICK_KEY);
  } catch {
    return null;
  }
}

function remember(key) {
  try {
    localStorage.setItem(PICK_KEY, key);
  } catch {
    // Not remembered in private browsing.
  }
}

// The project's tuners, fetched on connecting and after project changes; an empty list when
// there are none or the server has no tuners yet.
export function useTuners(client, status) {
  const [tuners, setTuners] = useState([]);
  const load = useCallback(() => {
    client.send({ cmd: "tuner.read" }).then((r) => setTuners(r?.tuners || []), () => setTuners([]));
  }, [client]);
  useEffect(() => {
    if (status === "open") load();
  }, [status]);
  useEffect(() => {
    let timer = null;
    const off = client.on("event:project_changed", () => {
      clearTimeout(timer);
      timer = setTimeout(load, 300);
    });
    return () => {
      clearTimeout(timer);
      off();
    };
  }, [load]);
  return tuners;
}

// The tuner button, shown when the project has a tuner, and the tuner it opens: a big labelled
// button with `label`, a round icon otherwise.
export function TunerButton({ client, status, label = null }) {
  const tuners = useTuners(client, status);
  const [open, setOpen] = useState(false);
  if (tuners.length === 0) return null;
  const show = () => setOpen(true);
  return html`${label
      ? html`<button class="btn big" title="Tuner" onClick=${show}><${Icon} name="tuner" size=${18} />${label}</button>`
      : html`<${IconButton} icon="tuner" title="Tuner" cls="round" size=${22} onClick=${show} />`}
    ${open && html`<${Tuner} client=${client} initial=${tuners} onClose=${() => setOpen(false)} />`}`;
}

function Tuner({ client, initial, onClose }) {
  const [tuners, setTuners] = useState(initial);
  const [key, setKey] = useState(remembered);
  const held = useRef({});
  useEffect(() => {
    const watch = () => client.send({ cmd: "tuner.read", watch: true }).then((r) => setTuners(r?.tuners || []), () => {});
    watch();
    const timer = setInterval(watch, WATCH_MS);
    const off = client.on("event:tuner", (e) => setTuners(e.tuners || []));
    return () => {
      clearInterval(timer);
      off();
    };
  }, [client]);
  const tuner = pickTuner(tuners, key);
  const now = Date.now();
  const k = tuner ? tunerKey(tuner) : "";
  if (tuner?.pitch) held.current[k] = { pitch: tuner.pitch, at: now };
  const last = held.current[k];
  const pitch = tuner?.pitch || (last && now - last.at < HOLD_MS ? last.pitch : null);
  const fading = !tuner?.pitch && !!pitch;
  const choose = (t) => {
    remember(tunerKey(t));
    setKey(tunerKey(t));
  };
  return html`<${Modal} title="Tuner" cls="tuner-modal" onClose=${onClose}>
    ${tuners.length > 1 && html`<div class="tuner-choices" role="tablist">
      ${tuners.map((t) => html`<button role="tab" class=${`tuner-choice ${tunerKey(t) === k ? "on" : ""}`} aria-selected=${tunerKey(t) === k}
        onClick=${() => choose(t)}>${tunerLabel(t, tuners)}</button>`)}
    </div>`}
    ${tuner ? html`<${Reading} pitch=${pitch} fading=${fading} label=${tuners.length === 1 ? tunerLabel(tuner, tuners) : null} />`
      : html`<p class="dim">The project has no tuner any more.</p>`}
  </${Modal}>`;
}

function Reading({ pitch, fading, label }) {
  const note = splitNote(pitch?.note);
  const tuned = pitch && inTune(pitch.cents);
  const state = !pitch ? "none" : tuned ? "tuned" : "off";
  const cents = pitch ? Math.round(pitch.cents) : 0;
  return html`<div class=${`tuner ${state} ${fading ? "fading" : ""}`}>
    ${label && html`<div class="tuner-label dim">${label}</div>`}
    <div class="tuner-note" aria-live="polite">
      ${pitch ? html`<span class="tuner-name">${note.name}</span><span class="tuner-octave">${note.octave}</span>` : html`<span class="tuner-name">–</span>`}
    </div>
    <div class="tuner-scale" aria-hidden="true">
      <div class="tuner-zone" style=${{ left: `${needlePosition(-IN_TUNE_CENTS) * 100}%`, right: `${(1 - needlePosition(IN_TUNE_CENTS)) * 100}%` }}></div>
      ${[-50, -25, 0, 25, 50].map((c) => html`<div class=${`tuner-tick ${c === 0 ? "centre" : ""}`} style=${{ left: `${needlePosition(c) * 100}%` }}></div>`)}
      ${pitch && html`<div class="tuner-needle" style=${{ left: `${needlePosition(pitch.cents) * 100}%` }}></div>`}
    </div>
    <div class="tuner-ends dim"><span>♭</span><span>♯</span></div>
    <div class="tuner-readout mono">
      <span class="tuner-cents">${pitch ? `${cents > 0 ? "+" : ""}${cents} ct` : "no pitch"}</span>
      <span class="tuner-hz">${pitch ? `${pitch.hz.toFixed(1)} Hz` : ""}</span>
    </div>
  </div>`;
}
