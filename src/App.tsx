import { Activity, Children, isValidElement, memo, useCallback, useEffect, useEffectEvent, useId, useLayoutEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent, type CSSProperties, type ComponentPropsWithoutRef, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { invoke } from "@tauri-apps/api/core";
import { getVersion } from "@tauri-apps/api/app";
import { ask, open, save } from "@tauri-apps/plugin-dialog";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { listen } from "@tauri-apps/api/event";
import Icon from "./Icon";
import appFonts from "./appFonts.json";
import { chooseGreeting } from "./greetings";

const appUserNameKey = "pixel-synth-user-name";
const maxUserNameLength = 60;
const navigationSectionOrder = ["mixer", "library", "queue", "playlist", "controls"] as const;
type NavigationSection = typeof navigationSectionOrder[number];
type SectionSwipe = {
  section: "mixer" | "library" | "queue" | "playlist";
  axis: "x" | "y";
  direction: 1 | -1;
  opening: boolean;
};
type SectionTouch = {
  x: number;
  y: number;
  id: number;
  candidates: SectionSwipe[];
};

function readUserName() {
  return (localStorage.getItem(appUserNameKey) ?? "").trim().slice(0, maxUserNameLength);
}
import { checkAndroidUpdate, type AndroidUpdate } from "./androidUpdates";
const logo = new URL("./assets/logo.webp", import.meta.url).href;
const fullscreenPreferenceKey = "pixel-synth-fullscreen";
const smoothStopEnabledKey = "pixel-synth-smooth-stop";
const smoothStopDurationKey = "pixel-synth-smooth-stop-ms";
const defaultSmoothStopMs = 300;
const maxSmoothStopMs = 4000;

function readSmoothStopDuration() {
  const saved = Number(localStorage.getItem(smoothStopDurationKey) ?? defaultSmoothStopMs);
  return Number.isFinite(saved) ? Math.round(Math.max(0, Math.min(maxSmoothStopMs, saved))) : defaultSmoothStopMs;
}

function useTitleOverflow<ElementType extends HTMLElement>(title: string, mediaQuery?: string) {
  const containerRef = useRef<ElementType>(null);
  const textRef = useRef<HTMLSpanElement>(null);
  const [overflows, setOverflows] = useState(false);

  useEffect(() => {
    const container = containerRef.current;
    const text = textRef.current;
    if (!container || !text) return;
    const media = mediaQuery ? window.matchMedia(mediaQuery) : null;
    const measure = () => {
      const available = container.getBoundingClientRect().width;
      setOverflows((media?.matches ?? true) && available > 0 && text.getBoundingClientRect().width > available + .5);
    };
    const observer = new ResizeObserver(measure);
    observer.observe(container);
    observer.observe(text);
    media?.addEventListener("change", measure);
    measure();
    return () => {
      observer.disconnect();
      media?.removeEventListener("change", measure);
    };
  }, [title, mediaQuery]);
  return { containerRef, textRef, overflows };
}

const PlaylistSongTitle = memo(function PlaylistSongTitle({ title, expanded, onToggle }: { title: string; expanded: boolean; onToggle: () => void }) {
  const { containerRef, textRef, overflows } = useTitleOverflow<HTMLButtonElement>(title, "(max-width: 700px)");
  return <button ref={containerRef} type="button" className="playlist-track-title" title={title} aria-expanded={expanded}
    onClick={event => { event.stopPropagation(); onToggle(); }}>
    <span className={`playlist-track-marquee${overflows ? " is-long" : ""}`}>
      <span><span ref={textRef}>{title}</span></span>
      {overflows && <span aria-hidden="true">{title}</span>}
    </span>
  </button>;
});

const NowPlayingTitle = memo(function NowPlayingTitle({ title }: { title: string }) {
  const { containerRef, textRef, overflows } = useTitleOverflow<HTMLElement>(title);
  return <strong ref={containerRef} title={title}>
    <span className={`dock-title-track${overflows ? " is-long" : ""}`}>
      <span><span ref={textRef}>{title}</span></span>
      {overflows && <span className="dock-title-copy" aria-hidden="true">{title}</span>}
    </span>
  </strong>;
});

const MarqueeLabel = memo(function MarqueeLabel({ text }: { text: string }) {
  const { containerRef, textRef, overflows } = useTitleOverflow<HTMLSpanElement>(text);
  return <span ref={containerRef} className="mixer-marquee-label" title={text}>
    <span className={`mixer-marquee-track${overflows ? " is-overflowing" : ""}`}>
      <span><span ref={textRef}>{text}</span></span>
      {overflows && <span aria-hidden="true">{text}</span>}
    </span>
  </span>;
});

const LyricWords = memo(function LyricWords({ line, activeWord }: { line: string; activeWord: number | null }) {
  let wordIndex = 0;
  return <>{line.split(/(\s+)/).map((token, index) => {
    if (!token.trim()) return <span key={`space-${index}`}>{token}</span>;
    const word = wordIndex++;
    return <span key={`word-${word}`} className={word === activeWord ? "word-highlight" : undefined}>{token}</span>;
  })}</>;
});

type GuardedRangeProps = Omit<ComponentPropsWithoutRef<"input">, "type" | "value" | "onChange"> & {
  value: number;
  onValueChange: (value: number) => void;
};

function GuardedRange({ value, onValueChange, className, ...props }: GuardedRangeProps) {
  const gesture = useRef<{ id: number; origin: number; travel: number; vertical: boolean } | null>(null);
  const [preview, setPreview] = useState<number | null>(null);
  const min = Number(props.min ?? 0);
  const max = Number(props.max ?? 100);
  const step = Number(props.step ?? 1);

  useEffect(() => {
    if (!props.disabled) return;
    gesture.current = null;
    setPreview(null);
  }, [props.disabled]);

  function pointerValue(event: ReactPointerEvent<HTMLInputElement>, drag: NonNullable<typeof gesture.current>) {
    const position = drag.vertical ? -event.clientY : event.clientX;
    const raw = (position - drag.origin) / drag.travel * (max - min);
    return Math.min(max, Math.max(min, Number((min + Math.round(raw / step) * step).toFixed(6))));
  }

  function begin(event: ReactPointerEvent<HTMLInputElement>) {
    if (!event.isPrimary || event.button !== 0 || gesture.current) return;
    event.preventDefault();
    const input = event.currentTarget;
    input.focus({ preventScroll: true });
    const bounds = input.getBoundingClientRect();
    const vertical = bounds.height > bounds.width;
    const travel = Math.max(1, (vertical ? bounds.height : bounds.width) - 18);
    const origin = (vertical ? -bounds.bottom : bounds.left) + 9;
    const position = vertical ? -event.clientY : event.clientX;
    const thumbOffset = (input.valueAsNumber - min) / Math.max(1, max - min) * travel;
    const nearThumb = Math.abs(position - origin - thumbOffset) <= 9;
    const drag = { id: event.pointerId, origin: nearThumb ? position - thumbOffset : origin, travel, vertical };
    gesture.current = drag;
    input.setPointerCapture(event.pointerId);
    setPreview(pointerValue(event, drag));
  }

  function move(event: ReactPointerEvent<HTMLInputElement>) {
    const drag = gesture.current;
    if (drag?.id === event.pointerId) setPreview(pointerValue(event, drag));
  }

  function finish(event: ReactPointerEvent<HTMLInputElement>) {
    const drag = gesture.current;
    if (drag?.id !== event.pointerId) return;
    gesture.current = null;
    setPreview(null);
    if (event.type === "pointerup" && !props.disabled) onValueChange(pointerValue(event, drag));
  }

  return <input
    {...props}
    type="range"
    className={className ? `guarded-range ${className}` : "guarded-range"}
    value={preview ?? value}
    style={preview === null ? props.style : {
      ...props.style,
      "--range-progress": `${(preview - Number(props.min ?? 0)) / Math.max(1, Number(props.max ?? 100) - Number(props.min ?? 0)) * 100}%`,
    } as CSSProperties}
    onChange={event => onValueChange(event.currentTarget.valueAsNumber)}
    onPointerDown={begin}
    onPointerMove={move}
    onPointerUp={finish}
    onPointerCancel={finish}
    onLostPointerCapture={finish}
  />;
}

function useHoldButton(onTap: () => void, onHold: () => void): ComponentPropsWithoutRef<"button"> {
  const timer = useRef<number | undefined>(undefined);
  const origin = useRef<{ x: number; y: number } | null>(null);
  const held = useRef(false);

  function cancelHold() {
    window.clearTimeout(timer.current);
    origin.current = null;
  }

  useEffect(() => () => window.clearTimeout(timer.current), []);

  return {
    onPointerDown: event => {
      if (!event.isPrimary || event.button !== 0) return;
      held.current = false;
      origin.current = { x: event.clientX, y: event.clientY };
      event.currentTarget.setPointerCapture(event.pointerId);
      timer.current = window.setTimeout(() => {
        held.current = true;
        onHold();
      }, 500);
    },
    onPointerMove: event => {
      const start = origin.current;
      if (start && Math.hypot(event.clientX - start.x, event.clientY - start.y) > 10) cancelHold();
    },
    onPointerUp: cancelHold,
    onPointerCancel: cancelHold,
    onLostPointerCapture: cancelHold,
    onContextMenu: event => {
      event.preventDefault();
      cancelHold();
      held.current = true;
      onHold();
    },
    onKeyDown: event => {
      if (event.key === "ArrowDown") {
        event.preventDefault();
        onHold();
      } else if (event.key === "Enter" || event.key === " ") {
        held.current = false;
      }
    },
    onClick: () => {
      if (!held.current) onTap();
      held.current = false;
    },
  };
}

function SongLibraryTrigger({ expanded, onToggle, onOpenHistory }: {
  expanded: boolean;
  onToggle: () => void;
  onOpenHistory: () => void;
}) {
  const holdButton = useHoldButton(onToggle, onOpenHistory);
  return <button type="button" className="song-library-trigger" aria-label="Song Library"
    title="Song Library ? Hold for Played Songs" aria-description="Hold or press Down Arrow for Played Songs"
    aria-expanded={expanded} {...holdButton}><Icon name="music" /><span className="desktop-library-label">Library</span></button>;
}

function MetronomeControl({ enabled, disabled, onToggle, onOpenSettings }: {
  enabled: boolean;
  disabled: boolean;
  onToggle: () => void;
  onOpenSettings: () => void;
}) {
  const holdButton = useHoldButton(onToggle, onOpenSettings);

  return <div className="metronome-control">
    <button type="button" className={`metronome-toggle ${enabled ? "is-active" : ""}`} disabled={disabled}
      aria-label="Metronome" aria-pressed={enabled} aria-haspopup="dialog"
      aria-controls="metronome-settings" title="Metronome - Hold for settings"
      {...holdButton}>
      <Icon name="metronome" />
    </button>
  </div>;
}

const KEY_NAMES = ["C", "C#", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B"];

function readSongInstrumentOverrides(songPath: string): { enabled: boolean; program: number }[] {
  const defaults = Array.from({ length: 16 }, () => ({ enabled: false, program: 0 }));
  try {
    const saved: unknown = JSON.parse(localStorage.getItem(`gnsynth-instrument-overrides:${songPath}`) ?? "null");
    if (!Array.isArray(saved) || saved.length !== 16) return defaults;
    return saved.map(item => ({
      enabled: item?.enabled === true,
      program: Math.round(Math.max(0, Math.min(127, Number(item?.program) || 0))),
    }));
  } catch {
    return defaults;
  }
}

function transposedNote(tonic: number, transpose: number) {
  return KEY_NAMES[((tonic + transpose) % 12 + 12) % 12];
}

type AndroidPickerResult = { id: string; path: string | null; error: string | null };
type AndroidPickerMethod = "pickMidiFolder" | "pickMidiZip" | "pickSoundFont" | "pickPlaylistMidiFiles";
type AndroidRequestMethod = AndroidPickerMethod | "requestLocalNetworkAccess" | "getStarterLibrary" | "downloadStarterLibrary" | "getSharedMidiFolder" | "requestMidiStorage" | "pickSharedMidiFiles";
type AndroidVirtualMidiBridge = {
};
type AndroidDisplayBridge = {
  getStatusBarHidden: () => boolean;
  setStatusBarHidden: (hidden: boolean) => void;
  refreshStatusBarOverlap: () => void;
  getMaxRefreshRate?: () => number;
  setRefreshRateMode?: (mode: RefreshRateMode) => void;
};
type RefreshRateMode = "low" | "high";
type StartupResult = "ok" | "failed" | "not_run";
type AlphaStartupReport = {
  library: StartupResult;
  audio: StartupResult;
  startupMs: number;
  libraryMs: number | null;
  audioMs: number | null;
  libraryError: "permission_denied" | "storage_full" | "archive_missing" | "archive_invalid" | "other" | null;
};
type AndroidAlphaDiagnosticsBridge = {
  isAlphaDiagnosticsAvailable?: () => boolean;
  isAlphaDiagnosticsEnabled?: () => boolean;
  setAlphaDiagnosticsEnabled?: (enabled: boolean) => boolean;
  reportAlphaStartup?: (report: string) => void;
  reportUserName?: (name: string) => void;
};

declare global {
  interface Window {
    GNSynthAndroid?: Record<AndroidRequestMethod, (callbackId: string) => void> & AndroidVirtualMidiBridge & AndroidDisplayBridge & AndroidAlphaDiagnosticsBridge & {
      cancelStarterLibraryDownload: () => void;
      getStarterDownloadPercent?: () => number;
      releasePlaylistMidiFiles: () => void;
      installUpdate: (callbackId: string, tag: string, assetId: number, size: number, digest: string) => void;
      cancelAppUpdate?: (callbackId: string) => boolean;
      supportsFloatingLyrics?: () => boolean;
      isFloatingLyricsEnabled?: () => boolean;
      setFloatingLyricsEnabled?: (enabled: boolean) => void;
      setFloatingLyricsAppearance?: (font: string, surface: string, text: string, muted: string, accent: string) => void;
    };
    __gnsynthAndroidPickerResult?: (result: AndroidPickerResult) => void;
    __gnsynthAndroidPickerImportStarted?: (id: string) => void;
    __gnsynthStarterLibraryProgress?: (percent: number) => void;
    __gnsynthUpdateProgress?: (id: string, received: number, total: number) => void;
    __gnsynthUpdateDownloadFinished?: (id: string) => void;
    __gnsynthHandleAndroidBack?: () => boolean;
  }
}

const androidPickerPending = new Map<string, {
  resolve: (path: string | null) => void;
  reject: (error: Error) => void;
  onImportStarted?: () => void;
}>();
let androidPickerSequence = 0;

if (typeof window !== "undefined") {
  window.__gnsynthAndroidPickerImportStarted = id => androidPickerPending.get(id)?.onImportStarted?.();
  window.__gnsynthAndroidPickerResult = (result) => {
    const pending = androidPickerPending.get(result.id);
    if (!pending) return;
    androidPickerPending.delete(result.id);
    if (result.error) pending.reject(new Error(result.error));
    else pending.resolve(result.path);
  };
}

function requestAndroidPicker(method: AndroidRequestMethod, onImportStarted?: () => void): Promise<string | null> {
  return requestAndroidResult((bridge, callbackId) => bridge[method](callbackId), onImportStarted);
}

function requestAndroidResult(
  request: (bridge: NonNullable<Window["GNSynthAndroid"]>, callbackId: string) => void,
  onImportStarted?: () => void,
): Promise<string | null> {
  const bridge = typeof window !== "undefined" ? window.GNSynthAndroid : undefined;
  if (!bridge) return Promise.reject(new Error("The native Android picker bridge is not available."));
  const callbackId = `gnsynth-picker-${Date.now()}-${++androidPickerSequence}`;
  return new Promise((resolve, reject) => {
    androidPickerPending.set(callbackId, { resolve, reject, onImportStarted });
    try {
      request(bridge, callbackId);
    } catch (error) {
      androidPickerPending.delete(callbackId);
      reject(error instanceof Error ? error : new Error(String(error)));
    }
  });
}

type EngineInfo = { initialized: boolean; soundfont_id: number | null; midi_loaded: boolean };
type AudioOutputMode = "automatic" | "advanced";
type AudioRouting = { main: string; monitor: string };
type AudioRenderProgress = [main: number, monitor: number | null] | null;

function audioIsRendering(before: AudioRenderProgress, after: AudioRenderProgress) {
  return before !== null && after !== null && after[0] > before[0] &&
    (after[1] === null || (before[1] !== null && after[1] > before[1]));
}

async function confirmAudioRendering() {
  const before = await invoke<AudioRenderProgress>("audio_render_progress");
  await new Promise<void>(resolve => window.setTimeout(resolve, 1250));
  return audioIsRendering(before, await invoke<AudioRenderProgress>("audio_render_progress"));
}
type AudioOutputDevice = { id: string; legacyId?: string; name: string; isDefault: boolean; channels: number | null; sampleRate: number | null };
type MidiOutputDevice = { id: string; name: string };
type OutputDelaySettings = { mainOutputDelayMs: number; monitorOutputDelayMs: number };
type ForceMidiOut = { enabled: boolean; bassOutput: string; percussionOutput: string };

function MidiOutIndicator({ channel }: { channel: number }) {
  return <span className="midi-out-indicator" data-midi-out-channel={channel} title="External MIDI output" hidden>
    <i aria-hidden="true" /> MIDI OUT
  </span>;
}

function MixerChannelNumber({ index, voiceMelody, percussion, bass }: { index: number; voiceMelody: boolean; percussion: boolean; bass: boolean }) {
  return <span className="mixer-channel-number">
    {String(index + 1).padStart(2, "0")}
    {voiceMelody && <span role="img" aria-label="Voice melody" title="Voice melody"><Icon name="lips" /></span>}
    {percussion && <span role="img" aria-label="Detected percussion" title="Detected percussion"><Icon name="drum" /></span>}
    {bass && <span role="img" aria-label="Detected bass" title="Detected bass"><Icon name="bass-clef" /></span>}
  </span>;
}

function ChannelPeakMeters({ channel, advanced, mainMuted, labelled = false }: { channel: number; advanced: boolean; mainMuted: boolean; labelled?: boolean }) {
  const buses = advanced ? ["Main", "Monitor"] : ["Main"];
  return <span className={`channel-peak-meters${labelled ? " channel-peak-meters-labelled" : ""}`}>
    {buses.map(bus => <span key={bus} className="channel-peak-meter" role="img" aria-label={`Channel ${channel + 1} ${bus} output peak`}>
      {labelled && <span aria-hidden="true">{bus}</span>}
      <span className="channel-peak-track">
        <i className={`channel-peak-fill${bus === "Main" && mainMuted ? " channel-peak-fill-muted" : ""}`} data-meter-channel={channel} data-meter-bus={bus} />
      </span>
    </span>)}
  </span>;
}

type ChannelEqGains = [number, number, number];
type MixerChannel = { channel: number; volume: number; pan: number; volumeOverride: boolean; panOverride: boolean; reverbDepth: number; monitorSend: number; externalMidiOutput: string | null; eq: ChannelEqGains; muted: boolean; solo: boolean };
const channelEqBands = ["Bass", "Mid", "Treble"] as const;
const channelEqFrequencies = { Bass: "120 Hz", Mid: "1 kHz", Treble: "6 kHz" };
const maxChannelEqGain = 12;

function ChannelTileEq({ channel, gains, onOpen }: { channel: number; gains: ChannelEqGains; onOpen: (origin: DOMRect) => void }) {
  const bands = ["Low", "Mid", "High"] as const;
  const readouts = gains.map(gain => `${gain > 0 ? "+" : gain < 0 ? "−" : ""}${Math.abs(gain)}`);
  const description = bands.map((band, index) => `${band} ${readouts[index]} dB`).join(", ");
  return <button type="button" className="channel-tile-eq" aria-haspopup="dialog"
    aria-label={`Open channel ${channel + 1} EQ. ${description}`} title={description}
    onClick={event => onOpen(event.currentTarget.getBoundingClientRect())}>
    {bands.map((band, index) => <span key={band} className="channel-tile-eq-band"
      data-gain={gains[index] > 0 ? "boost" : gains[index] < 0 ? "cut" : "flat"} aria-hidden="true">
      <span className="channel-tile-eq-dial" style={{ "--eq-angle": `${gains[index] / maxChannelEqGain * 135}deg` } as CSSProperties} />
    </span>)}
  </button>;
}

function RotaryKnob({ label, value, readout, min = 0, max, neutral = min, disabled, onChange }: {
  label: string; value: number; readout: string; min?: number; max: number; neutral?: number;
  disabled: boolean; onChange: (value: number) => void;
}) {
  const drag = useRef<{ pointerId: number; startY: number; value: number } | null>(null);
  const range = max - min;
  const position = (value - min) / range * 270;
  function setValue(next: number) {
    if (!disabled) onChange(Math.max(min, Math.min(max, next)));
  }

  return <div className="channel-eq-knob" tabIndex={disabled ? -1 : 0} role="slider" aria-label={label}
      aria-orientation="vertical" aria-disabled={disabled} aria-valuemin={min} aria-valuemax={max}
      aria-valuenow={value} aria-valuetext={readout}
      style={{
        "--eq-position": `${position}deg`,
        "--eq-angle": `${position - 135}deg`,
        "--knob-neutral": `${(neutral - min) / range * 270}deg`,
      } as CSSProperties}
      onPointerDown={event => {
        if (disabled || !event.isPrimary || event.button !== 0) return;
        event.currentTarget.focus({ preventScroll: true });
        event.currentTarget.setPointerCapture(event.pointerId);
        drag.current = { pointerId: event.pointerId, startY: event.clientY, value };
      }}
      onPointerMove={event => {
        const current = drag.current;
        if (current?.pointerId === event.pointerId) {
          setValue(current.value + Math.round((current.startY - event.clientY) * range / 120));
        }
      }}
      onLostPointerCapture={event => { if (drag.current?.pointerId === event.pointerId) drag.current = null; }}
      onKeyDown={event => {
        switch (event.key) {
          case "ArrowUp":
          case "ArrowRight": setValue(value + 1); break;
          case "ArrowDown":
          case "ArrowLeft": setValue(value - 1); break;
          case "Home": setValue(min); break;
          case "End": setValue(max); break;
          default: return;
        }
        event.preventDefault();
      }}>
      <span className="channel-eq-knob-face" aria-hidden="true"><i /></span>
    </div>;
}

function EqKnob({ band, gain, disabled, onChange }: { band: typeof channelEqBands[number]; gain: number; disabled: boolean; onChange: (value: number) => void }) {
  const readout = `${gain > 0 ? "+" : ""}${gain} dB`;
  return <div className="channel-eq-knob-group">
    <div className="channel-eq-band-label"><strong>{band}</strong><small>{channelEqFrequencies[band]}</small></div>
    <RotaryKnob label={`${band} EQ`} value={gain} readout={readout}
      min={-maxChannelEqGain} max={maxChannelEqGain} neutral={0} disabled={disabled} onChange={onChange} />
    <div className="channel-eq-knob-adjust">
      <output>{readout}</output>
      <button type="button" className="btn" aria-label={`Decrease ${band} EQ by 1 dB`}
        disabled={disabled || gain <= -maxChannelEqGain} onClick={() => onChange(gain - 1)}>−</button>
      <button type="button" className="btn" aria-label={`Increase ${band} EQ by 1 dB`}
        disabled={disabled || gain >= maxChannelEqGain} onClick={() => onChange(gain + 1)}>+</button>
    </div>
  </div>;
}

function StripKnob({ caption, ...props }: ComponentPropsWithoutRef<typeof RotaryKnob> & { caption: string }) {
  return <div className="desktop-strip-knob">
    <RotaryKnob {...props} />
    <span>{caption}</span>
    <output>{props.readout}</output>
  </div>;
}
type SongEntry = { title: string; path: string; number: string | null };
type SongSuggestion = { song: SongEntry; reason: string };
type IndexedLibrary = { directory: string; songs: SongEntry[]; removedSongs: SongEntry[] };
type LibrarySongAction = { kind: "clone" | "delete" } | { kind: "rename"; title: string };
const libraryBrowsePageSize = 40;
const alphaDiagnosticsDetails = "GNSynth sends a compatibility report to PostHog with your phone model, Android and app versions, processor, approximate RAM and free storage, and startup timings and results. It also shares the name or nickname you save.";

function midiIndexErrorCode(error: unknown): AlphaStartupReport["libraryError"] {
  const message = String(error).toLowerCase();
  if (/permission denied|access is denied|eacces/.test(message)) return "permission_denied";
  if (/no space left|disk full|enospc/.test(message)) return "storage_full";
  if (/file not found|no such file/.test(message)) return "archive_missing";
  if (/not a valid or supported zip|could not read zip|no .mid or .midi/.test(message)) return "archive_invalid";
  return "other";
}

type PreferencesQr = { url: string; svg: string; title: string };

function finishSurfaceClose(surface: HTMLElement | null, finish: () => void) {
  if (!surface || window.matchMedia("(prefers-reduced-motion: reduce)").matches) {
    finish();
    return;
  }
  if (surface.hasAttribute("data-motion-closing")) return;
  surface.setAttribute("data-motion-closing", "");
  window.setTimeout(() => { if (surface.isConnected) finish(); }, 160);
}

function closeMotionDialog(dialog: HTMLDialogElement | null, afterClose?: () => void) {
  if (!dialog?.open) return;
  finishSurfaceClose(dialog, () => {
    dialog.close();
    dialog.removeAttribute("data-motion-closing");
    afterClose?.();
  });
}

function useExitPresence(open: boolean, exitMs: number) {
  const [retained, setRetained] = useState(open);
  useLayoutEffect(() => {
    if (open) {
      setRetained(true);
      return;
    }
    if (!retained) return;
    const timer = window.setTimeout(() => setRetained(false),
      window.matchMedia("(prefers-reduced-motion: reduce)").matches ? 0 : exitMs);
    return () => window.clearTimeout(timer);
  }, [open, retained, exitMs]);
  return open || retained;
}

function flashCollectionButton(button: HTMLButtonElement | null) {
  const pulse = button?.querySelector(".collection-nav-pulse");
  if (!pulse) return;
  pulse.getAnimations().forEach(animation => animation.cancel());
  const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  pulse.animate(reducedMotion
    ? [{ opacity: .7 }, { opacity: .7 }]
    : [{ opacity: 0 }, { opacity: .85, offset: .35 }, { opacity: 0 }],
    { duration: 1000, easing: "ease-in-out" });
}

function SongActionsExpand({ open, children }: { open: boolean; children: () => ReactNode }) {
  const visible = useExitPresence(open, 200);
  if (!visible) return null;
  return <div className={`song-actions-expand${open ? " is-open" : ""}`} inert={!open}>
    <div className="song-actions-clip">{children()}</div>
  </div>;
}

function UserNamePrompt({ onSave, onSkip }: {
  onSave: (name: string) => void;
  onSkip: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [name, setName] = useState("");
  useEffect(() => { dialog.current?.showModal(); }, []);
  const skip = () => closeMotionDialog(dialog.current, onSkip);
  return <dialog ref={dialog} className="preferences-qr-dialog user-name-prompt motion-dialog" aria-labelledby="user-name-title"
    onCancel={event => { event.preventDefault(); skip(); }}>
    <form className="preferences-qr-content" onSubmit={event => {
      event.preventDefault();
      if (name.trim()) closeMotionDialog(dialog.current, () => onSave(name));
    }}>
      <h2 id="user-name-title">What should GNSynth call you?</h2>
      <label>Name<input value={name} maxLength={maxUserNameLength} onChange={event => setName(event.currentTarget.value)} autoComplete="nickname" /></label>
      <div className="user-name-actions">
        <button type="button" className="btn" onClick={skip}>Not now</button>
        <button type="submit" className="btn btn-primary" disabled={!name.trim()}>Save name</button>
      </div>
    </form>
  </dialog>;
}

function UsernameSettings({ name, onSave }: { name: string; onSave: (name: string) => void }) {
  const [draft, setDraft] = useState(name);
  return <form className="username-settings" onSubmit={event => {
    event.preventDefault();
    onSave(draft);
    setDraft(draft.trim());
  }}>
    <label htmlFor="preferences-username"><strong>Username</strong></label>
    <div className="username-settings-controls">
      <input id="preferences-username" value={draft} maxLength={maxUserNameLength} onChange={event => setDraft(event.currentTarget.value)} autoComplete="nickname" />
      <button type="submit" className="btn" aria-label="Save username">Save</button>
    </div>
  </form>;
}

function PreferencesQrDialog({ qr, onClose }: { qr: PreferencesQr; onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => { dialog.current?.showModal(); }, []);

  const dismiss = () => closeMotionDialog(dialog.current, onClose);
  return <dialog ref={dialog} className="preferences-qr-dialog motion-dialog" aria-labelledby="preferences-qr-title"
    onCancel={event => { event.preventDefault(); dismiss(); }}
    onClick={event => { if (event.target === event.currentTarget) dismiss(); }}>
    <section className="preferences-qr-content">
      <header><h2 id="preferences-qr-title">{qr.title}</h2><button type="button" className="preferences-close" aria-label="Close QR code" onClick={dismiss}><Icon name="x" /></button></header>
      <img alt={`QR code for ${qr.title}`} src={`data:image/svg+xml,${encodeURIComponent(qr.svg)}`} />
      <a href={qr.url} target="_blank" rel="noreferrer">{qr.url}</a>
    </section>
  </dialog>;
}

function AppSelect({ id, "aria-label": label, value, children, disabled, condensed, marquee, displayLabel, onChange }: {
  id?: string;
  "aria-label": string;
  value: string | number;
  children: ReactNode;
  disabled?: boolean;
  condensed?: boolean;
  marquee?: boolean;
  displayLabel?: string;
  onChange: (value: string) => void;
}) {
  const menuId = useId();
  const trigger = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const menuVisible = useExitPresence(open, 160);
  const typographyClass = condensed ? " app-choice-condensed" : "";
  function closeMenu() {
    setOpen(false);
    trigger.current?.focus({ preventScroll: true });
  }

  useLayoutEffect(() => {
    const popup = menu.current;
    const button = trigger.current;
    if (!open || !popup || !button) return;

    function positionMenu() {
      if (!popup || !button) return;
      const anchor = button.getBoundingClientRect();
      const viewport = window.visualViewport;
      const viewportLeft = viewport?.offsetLeft ?? 0;
      const viewportTop = viewport?.offsetTop ?? 0;
      const viewportRight = viewportLeft + (viewport?.width ?? window.innerWidth);
      const viewportBottom = viewportTop + (viewport?.height ?? window.innerHeight);
      const gap = 4;
      const margin = 8;
      const above = anchor.top - viewportTop - gap - margin;
      const below = viewportBottom - anchor.bottom - gap - margin;
      const preferredWidth = button.closest(".preferences-window") ? anchor.width : Math.max(anchor.width, 192);
      const width = Math.min(preferredWidth, viewportRight - viewportLeft - 2 * margin);
      const left = Math.max(viewportLeft + margin, Math.min(anchor.left, viewportRight - margin - width));
      popup.style.width = `${width}px`;
      popup.style.left = `${left}px`;
      const openAbove = below < Math.min(280, popup.scrollHeight + 2) && above > below;
      popup.style.top = `${openAbove ? anchor.top - gap : anchor.bottom + gap}px`;
      popup.style.maxHeight = `${Math.max(0, Math.min(280, openAbove ? above : below))}px`;
      popup.style.transform = openAbove ? "translateY(-100%)" : "";
    }

    const dismissOutside = (event: PointerEvent) => {
      if (event.target instanceof Node && !popup.contains(event.target) && !button.contains(event.target)) setOpen(false);
    };
    const dismissOnScroll = (event: Event) => {
      if (event.target instanceof Node && event.target.contains(button)) setOpen(false);
    };
    positionMenu();
    const option = popup.querySelector<HTMLButtonElement>('[aria-selected="true"]:not(:disabled)')
      ?? popup.querySelector<HTMLButtonElement>("button:not(:disabled)");
    (option ?? popup).focus({ preventScroll: true });
    option?.scrollIntoView({ block: "nearest" });
    popup.addEventListener("close", closeMenu);
    document.addEventListener("pointerdown", dismissOutside, true);
    window.addEventListener("scroll", dismissOnScroll, true);
    window.addEventListener("resize", positionMenu);
    window.visualViewport?.addEventListener("resize", positionMenu);
    return () => {
      popup.removeEventListener("close", closeMenu);
      document.removeEventListener("pointerdown", dismissOutside, true);
      window.removeEventListener("scroll", dismissOnScroll, true);
      window.removeEventListener("resize", positionMenu);
      window.visualViewport?.removeEventListener("resize", positionMenu);
    };
  }, [open]);

  if (!window.GNSynthAndroid && !marquee && displayLabel === undefined) {
    return <select id={id} className={condensed ? "app-choice-condensed" : undefined} aria-label={label} value={value} disabled={disabled} onChange={event => onChange(event.currentTarget.value)}>
      {children}
    </select>;
  }

  const options = Children.toArray(children).flatMap(child => isValidElement<ComponentPropsWithoutRef<"option">>(child) && child.type === "option"
    ? [{ value: String(child.props.value ?? child.props.children), label: child.props.children, disabled: child.props.disabled }]
    : []);
  const selected = options.find(option => option.value === String(value)) ?? options.find(option => !option.disabled);
  const renderChoiceLabel = (content: ReactNode) => marquee
    ? <MarqueeLabel text={Children.toArray(content).join("")} />
    : content;
  return <>
    <button ref={trigger} id={id} type="button" className={`app-choice-trigger${typographyClass}`} aria-label={label}
      aria-haspopup="listbox" aria-expanded={open} aria-controls={open ? menuId : undefined} disabled={disabled}
      onClick={() => setOpen(current => !current)}
      onKeyDown={event => {
        if (event.key === "ArrowDown" || event.key === "ArrowUp") {
          event.preventDefault();
          setOpen(true);
        }
      }}>
      <span>{renderChoiceLabel(displayLabel ?? selected?.label ?? value)}</span><Icon name="chevron-down" />
    </button>
    {menuVisible && createPortal(<div ref={menu} id={menuId} className={`app-choice-menu${typographyClass}${open ? " is-open" : ""}`}
      role="listbox" tabIndex={-1} aria-label={label} inert={!open}
      onKeyDown={event => {
        if (event.key === "Escape" || event.key === "Tab") {
          if (event.key === "Escape") {
            event.preventDefault();
            event.stopPropagation();
          }
          closeMenu();
          return;
        }
        if (!["ArrowUp", "ArrowDown", "Home", "End"].includes(event.key)) return;
        const enabled = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>("button:not(:disabled)"));
        const current = enabled.findIndex(option => option === document.activeElement);
        const next = event.key === "Home" ? 0 : event.key === "End" ? enabled.length - 1
          : Math.max(0, Math.min(enabled.length - 1, current + (event.key === "ArrowUp" ? -1 : 1)));
        event.preventDefault();
        enabled[next]?.focus();
      }}
      onTouchStart={event => event.stopPropagation()} onTouchEnd={event => event.stopPropagation()}>
      {options.map(option => <button key={option.value} type="button" role="option" tabIndex={-1}
        aria-selected={option === selected} disabled={option.disabled}
        onClick={() => {
          closeMenu();
          if (option.value !== String(value)) onChange(option.value);
        }}>
        {renderChoiceLabel(option.label)}
      </button>)}
    </div>, document.body)}
  </>;
}

async function waitForBackend(): Promise<void> {
  const deadline = Date.now() + 120_000;
  do {
    if (await invoke<boolean>("is_backend_ready")) return;
    await new Promise<void>(resolve => window.setTimeout(resolve, 250));
  } while (Date.now() < deadline);
  throw new Error("The app backend did not finish initializing.");
}
type PlayedSong = SongEntry & { id: number; playedAt: string; playedSeconds: number };
const playedSongDate = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" });
const appThemes = {
  dark: "Dark",
  light: "Light",
  amoled: "AMOLED",
  "aosp-light": "AOSP Light",
  "aosp-dark": "AOSP Dark",
} as const;
type AppTheme = keyof typeof appThemes;

function isAppTheme(value: string | null): value is AppTheme {
  return value !== null && Object.prototype.hasOwnProperty.call(appThemes, value);
}
type PlaylistEntry = { id: number; name: string; song_count: number };
type SoundFontEntry = { id: number | null; path: string; priority: number };
type ProfileEntry = { id: number; name: string; active: boolean };
type DetectedMidiKey = { tick: number; tonic: number; mode: string; label: string };
type MidiChordCue = { tick: number; root: number; suffix: string; bass: number; clear: boolean };
type LiveLyrics = {
  songTitle: string; lyricsAvailable: boolean; playing: boolean; currentTick: number;
  totalTicks: number; currentSeconds: number; totalSeconds: number; nextLine: string; currentLine: string; currentWord: string;
  currentLineNumber: number; totalLines: number; detectedTempo: number; currentBeat: number; beatsPerBar: number; beatElapsedSeconds: number; beatDurationSeconds: number;
  currentWordIndex: number | null; nextHighlightSeconds: number | null; nextHighlightKind: string | null;
  channelInstruments: string[];
};

const defaultChannels = (): MixerChannel[] => Array.from({ length: 16 }, (_, channel) => ({
  channel, volume: 100, pan: 64, volumeOverride: false, panOverride: false, reverbDepth: 0, monitorSend: 40, externalMidiOutput: null, eq: [0, 0, 0], muted: channel === 0, solo: false,
}));
const GM_PROGRAMS = ["ACOUSTIC GRAND PIANO", "BRIGHT ACOUSTIC PIANO", "ELECTRIC GRAND PIANO", "HONKY-TONK PIANO", "ELECTRIC PIANO 1", "ELECTRIC PIANO 2", "HARPSICHORD", "CLAVINET", "CELESTA", "GLOCKENSPIEL", "MUSIC BOX", "VIBRAPHONE", "MARIMBA", "XYLOPHONE", "TUBULAR BELLS", "DULCIMER", "DRAWBAR ORGAN", "PERCUSSIVE ORGAN", "ROCK ORGAN", "CHURCH ORGAN", "REED ORGAN", "ACCORDION", "HARMONICA", "TANGO ACCORDION", "ACOUSTIC GUITAR NYLON", "ACOUSTIC GUITAR STEEL", "ELECTRIC GUITAR JAZZ", "ELECTRIC GUITAR CLEAN", "ELECTRIC GUITAR MUTED", "OVERDRIVEN GUITAR", "DISTORTION GUITAR", "GUITAR HARMONICS", "ACOUSTIC BASS", "FINGERED BASS", "PICKED BASS", "FRETLESS BASS", "SLAP BASS 1", "SLAP BASS 2", "SYNTH BASS 1", "SYNTH BASS 2", "VIOLIN", "VIOLA", "CELLO", "CONTRABASS", "TREMOLO STRINGS", "PIZZICATO STRINGS", "ORCHESTRAL HARP", "TIMPANI", "STRING ENSEMBLE 1", "STRING ENSEMBLE 2", "SYNTH STRINGS 1", "SYNTH STRINGS 2", "CHOIR Aahs", "VOICE Oohs", "SYNTH VOICE", "ORCHESTRA HIT", "TRUMPET", "TROMBONE", "TUBA", "MUTED TRUMPET", "FRENCH HORN", "BRASS SECTION", "SYNTH BRASS 1", "SYNTH BRASS 2", "SOPRANO SAX", "ALTO SAX", "TENOR SAX", "BARITONE SAX", "OBOE", "ENGLISH HORN", "BASSOON", "CLARINET", "PICCOLO", "FLUTE", "RECORDER", "PAN FLUTE", "BLOWN BOTTLE", "SHAKUHACHI", "WHISTLE", "OCARINA", "SQUARE LEAD", "SAWTOOTH LEAD", "CALLIOPE LEAD", "CHIFF LEAD", "CHARANG LEAD", "VOICE LEAD", "FIFTHS LEAD", "BASS + LEAD", "NEW AGE PAD", "WARM PAD", "POLYSYNTH PAD", "CHOIR PAD", "BOWED PAD", "METALLIC PAD", "HALO PAD", "SWEEP PAD", "RAIN FX", "SOUNDTRACK FX", "CRYSTAL FX", "ATMOSPHERE FX", "BRIGHTNESS FX", "GOBLINS FX", "ECHOES FX", "SCI-FI FX", "SITAR", "BANJO", "SHAMISEN", "KOTO", "KALIMBA", "BAG PIPE", "FIDDLE", "SHANAI", "TINKLE BELL", "AGOGO", "STEEL DRUMS", "WOODBLOCK", "TAIKO DRUM", "MELODIC TOM", "SYNTH DRUM", "REVERSE CYMBAL", "GUITAR FRET NOISE", "BREATH NOISE", "SEASHORE", "BIRD TWEET", "TELEPHONE RING", "HELICOPTER", "APPLAUSE", "GUNSHOT"];

const channelName = (n: number) => n === 9 ? "DRUMS" : `CH ${String(n + 1).padStart(2, "0")}`;
const formatSongDuration = (seconds: number) => {
  if (!Number.isFinite(seconds) || seconds <= 0) return "—";
  const total = Math.round(seconds);
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const secs = total % 60;
  return hours > 0 ? `${hours}:${String(minutes).padStart(2, "0")}:${String(secs).padStart(2, "0")}` : `${minutes}:${String(secs).padStart(2, "0")}`;
};

const displayDpiOptions = [72, 78, 84, 90, 96, 102, 108, 114, 120, 132, 144, 156, 168];
const preferenceSections = {
  general: "General", audio: "Audio Outputs", midi: "MIDI Outputs", library: "MIDI Library",
  soundfonts: "SoundFont Library", profiles: "Profiles", security: "Web Security", backup: "Backup & Import",
};

type WifiMidiSettings = { id: string; name: string; address: string; enabled: boolean };
const MIDI_TIMING_TRIM_MIN = -250;
const MIDI_TIMING_TRIM_MAX = 500;
const MIDI_TIMING_TRIM_BUTTON_STEP = 5;

function WifiMidiQrScanner({ onScan, onCancel }: {
  onScan: (address: string) => void;
  onCancel: () => void;
}) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const videoRef = useRef<HTMLVideoElement>(null);
  const [status, setStatus] = useState("Starting camera?");
  const dismiss = () => closeMotionDialog(dialogRef.current, onCancel);

  useEffect(() => {
    const dialog = dialogRef.current;
    const video = videoRef.current;
    if (!dialog || !video) return;
    dialog.showModal();

    let active = true;
    let stream: MediaStream | undefined;
    let timer: number | undefined;

    function stopCamera() {
      active = false;
      window.clearTimeout(timer);
      stream?.getTracks().forEach(track => track.stop());
      if (video) video.srcObject = null;
    }

    async function startCamera(preview: HTMLVideoElement) {
      try {
        if (!navigator.mediaDevices?.getUserMedia) {
          throw new Error("Camera access is unavailable in this window.");
        }
        const { default: decodeQr } = await import("jsqr");
        if (!active) return;
        stream = await navigator.mediaDevices.getUserMedia({
          audio: false,
          video: { facingMode: { ideal: "environment" }, width: { ideal: 1280 }, height: { ideal: 720 } },
        });
        if (!active) {
          stopCamera();
          return;
        }
        for (const track of stream.getVideoTracks()) {
          track.addEventListener("ended", () => {
            if (!active) return;
            stopCamera();
            setStatus("The camera disconnected. Close the scanner and try again.");
          }, { once: true });
        }
        preview.srcObject = stream;
        await preview.play();
        if (!active) return;

        const canvas = document.createElement("canvas");
        const context = canvas.getContext("2d", { willReadFrequently: true });
        if (!context) throw new Error("Could not read camera frames.");
        const frameContext = context;
        let rejectedPayload: string | undefined;
        setStatus("Point the camera at the receiver's QR code.");

        async function scanFrame() {
          if (!active) return;
          try {
            if (preview.readyState >= HTMLMediaElement.HAVE_CURRENT_DATA && preview.videoWidth && preview.videoHeight) {
              const scale = Math.min(1, 960 / Math.max(preview.videoWidth, preview.videoHeight));
              const width = Math.max(1, Math.round(preview.videoWidth * scale));
              const height = Math.max(1, Math.round(preview.videoHeight * scale));
              if (canvas.width !== width) canvas.width = width;
              if (canvas.height !== height) canvas.height = height;
              frameContext.drawImage(preview, 0, 0, width, height);
              const frame = frameContext.getImageData(0, 0, width, height);
              const qr = decodeQr(frame.data, width, height);
              if (qr && qr.data !== rejectedPayload) {
                let address: string | undefined;
                try {
                  address = await invoke<string>("parse_wifi_midi_qr", { payload: qr.data });
                } catch {
                  rejectedPayload = qr.data;
                  if (active) setStatus("This QR code needs a receiver IP address and UDP port. Keep scanning.");
                }
                if (!active) return;
                if (address) {
                  stopCamera();
                  closeMotionDialog(dialog, () => onScan(address));
                  return;
                }
              }
            }
            timer = window.setTimeout(() => void scanFrame(), 150);
          } catch {
            if (!active) return;
            stopCamera();
            setStatus("Could not read camera frames. Close the scanner and try again.");
          }
        }

        void scanFrame();
      } catch (error) {
        if (!active) return;
        stopCamera();
        setStatus(error instanceof DOMException && error.name === "NotAllowedError"
          ? "Allow camera access, then open Scan QR again."
          : error instanceof DOMException && error.name === "NotFoundError"
            ? "No camera was found."
            : error instanceof Error ? error.message : String(error));
      }
    }

    void startCamera(video);
    return () => {
      stopCamera();
      dialog.close();
    };
  }, [onScan]);

  return <dialog ref={dialogRef} className="midi-qr-dialog motion-dialog" aria-label="Scan Wi-Fi MIDI QR code"
    onCancel={event => { event.preventDefault(); dismiss(); }}
    onKeyDown={event => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      event.stopPropagation();
      dismiss();
    }}>
    <video ref={videoRef} autoPlay playsInline muted aria-label="Camera preview" />
    <p role="status">{status}</p>
    <button type="button" className="btn" autoFocus onClick={dismiss}>Cancel</button>
  </dialog>;
}

function WifiMidiOutput({ saved, available, onSave, onToast }: {
  saved: WifiMidiSettings;
  available: boolean;
  onSave: (settings: WifiMidiSettings) => Promise<void>;
  onToast: (text: string) => void;
}) {
  const [name, setName] = useState(saved.name);
  const [address, setAddress] = useState(saved.address);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const [scanning, setScanning] = useState(false);
  const [addressHighlighted, setAddressHighlighted] = useState(false);
  const highlightTimer = useRef<number>(undefined);
  useEffect(() => () => window.clearTimeout(highlightTimer.current), []);

  const applyScannedAddress = useCallback((address: string) => {
    setAddress(address);
    setMessage("");
    setScanning(false);
    setAddressHighlighted(true);
    window.clearTimeout(highlightTimer.current);
    highlightTimer.current = window.setTimeout(() => setAddressHighlighted(false), 1000);
    onToast("Receiver address scanned. Save to apply it.");
  }, [onToast]);

  async function saveOutput(enabled: boolean, useSaved = false) {
    setBusy(true);
    setMessage("");
    try {
      if (enabled && window.GNSynthAndroid) await requestAndroidPicker("requestLocalNetworkAccess");
      const settings = await invoke<WifiMidiSettings>("set_wifi_midi_settings", {
        id: saved.id,
        name: useSaved ? saved.name : name,
        address: useSaved ? saved.address : address,
        enabled,
      });
      if (!useSaved) {
        setName(settings.name);
        setAddress(settings.address);
      }
      await onSave(settings);
    } catch (error) {
      setMessage(String(error));
    } finally {
      setBusy(false);
    }
  }

  async function testOutput() {
    setBusy(true);
    setMessage("");
    try {
      if (window.GNSynthAndroid) await requestAndroidPicker("requestLocalNetworkAccess");
      setMessage(await invoke<string>("send_wifi_midi_test", { id: saved.id }));
    } catch (error) {
      setMessage(String(error));
    } finally {
      setBusy(false);
    }
  }

  const changed = name.trim() !== saved.name || address.trim() !== saved.address;
  const titleId = saved.id + "-title";

  return <details className="preferences-setting-card midi-output-card">
    <summary className="wifi-midi-output-summary">
      <strong id={titleId}>{saved.name}</strong>
      <span className={available ? "midi-port-available" : undefined}>{saved.enabled ? "On" : "Off"}</span>
      <Icon name="chevron-down" />
    </summary>
    <div className="wifi-midi-output-fields">
      <label className="midi-output-switch">
        <input type="checkbox" role="switch" aria-labelledby={titleId} checked={saved.enabled}
          disabled={busy || (!saved.enabled && (!name.trim() || !address.trim()))}
          onChange={event => void saveOutput(event.currentTarget.checked, !event.currentTarget.checked)} />
        <span aria-hidden="true">{saved.enabled ? "On" : "Off"}</span>
      </label>
      <label className="midi-output-address">
        <span>Output name</span>
        <input value={name} maxLength={48} disabled={busy} onChange={event => setName(event.currentTarget.value)} />
      </label>
      <label className="midi-output-address">
        <span>Receiver IP address and UDP port</span>
        <input value={address} placeholder="192.168.1.50:5004" autoCapitalize="none" autoCorrect="off"
          className={addressHighlighted ? "wifi-midi-address-highlighted" : undefined}
          spellCheck={false} disabled={busy} onChange={event => setAddress(event.currentTarget.value)} />
      </label>
      <div className="midi-output-actions">
        <button type="button" className="btn btn-primary"
          disabled={busy || !changed || !name.trim() || (saved.enabled && !address.trim())}
          onClick={() => void saveOutput(saved.enabled)}>Save</button>
        <button type="button" className="btn" disabled={busy} onClick={() => setScanning(true)}>
          <Icon name="qr-code" /> Scan QR
        </button>
        <button type="button" className="btn" disabled={busy || !saved.enabled || !available} onClick={() => void testOutput()}>
          <Icon name="music" /> Send test note
        </button>
      </div>
      {message && <p role="status">{message}</p>}
      {scanning && <WifiMidiQrScanner onScan={applyScannedAddress} onCancel={() => setScanning(false)} />}
    </div>
  </details>;
}

export default function App() {
  const [soundfont, setSoundfont] = useState("");
  const [theme, setTheme] = useState<AppTheme>(() => {
    const saved = localStorage.getItem("pixel-synth-theme");
    return isAppTheme(saved) ? saved : "dark";
  });
  const isLightTheme = theme === "light" || theme === "aosp-light";
  const alternateTheme = theme.startsWith("aosp-") ? (isLightTheme ? "aosp-dark" : "aosp-light") : (isLightTheme ? "dark" : "light");
  const [focusView, setFocusView] = useState(false);
  const [isFullscreen, setIsFullscreen] = useState(false);
  const [androidStatusBarHidden, setAndroidStatusBarHidden] = useState(() => window.GNSynthAndroid?.getStatusBarHidden?.() ?? false);
  const [displayDpi, setDisplayDpi] = useState(() => {
    const saved = Number(localStorage.getItem("pixel-synth-display-dpi"));
    return displayDpiOptions.includes(saved) ? saved : 96;
  });
  const [maxRefreshRate, setMaxRefreshRate] = useState(() => window.GNSynthAndroid?.getMaxRefreshRate?.() ?? 60);
  const [refreshRateMode, setRefreshRateMode] = useState<RefreshRateMode>(() => {
    const saved = localStorage.getItem("gnsynth-refresh-rate");
    return saved === "high" ? "high" : "low";
  });
  const supportsHighRefreshRate = maxRefreshRate > 60;
  const effectiveRefreshRate = supportsHighRefreshRate ? refreshRateMode : "low";
  useEffect(() => {
    const updateDisplay = () => {
      if (!document.hidden) setMaxRefreshRate(window.GNSynthAndroid?.getMaxRefreshRate?.() ?? 60);
    };
    document.addEventListener("visibilitychange", updateDisplay);
    return () => document.removeEventListener("visibilitychange", updateDisplay);
  }, []);
  useEffect(() => {
    window.GNSynthAndroid?.setRefreshRateMode?.(effectiveRefreshRate);
  }, [effectiveRefreshRate]);
  const [appFont, setAppFont] = useState<keyof typeof appFonts>(() => {
    const saved = localStorage.getItem("pixel-synth-app-font");
    return (Object.keys(appFonts).find(font => font === saved) ?? "Inter") as keyof typeof appFonts;
  });
  const [toastEnabled, setToastEnabled] = useState(() => localStorage.getItem("pixel-synth-toast-enabled") === "true");
  const [preferencesOpen, setPreferencesOpen] = useState(false);
  const preferencesContentVisible = useExitPresence(preferencesOpen, 180);
  const [userName, setUserName] = useState(readUserName);
  const [namePromptOpen, setNamePromptOpen] = useState(() => !userName);
  const [launchGreeting] = useState(() => userName ? chooseGreeting(userName, new Date()) : "");
  const alphaDiagnosticsAvailable = window.GNSynthAndroid?.isAlphaDiagnosticsAvailable?.() ?? false;
  const [floatingLyricsAvailable] = useState(
    () => window.GNSynthAndroid?.supportsFloatingLyrics?.() ?? false,
  );
  const [floatingLyricsEnabled, setFloatingLyricsEnabled] = useState(
    () => window.GNSynthAndroid?.isFloatingLyricsEnabled?.() ?? false,
  );
  const [alphaDiagnosticsEnabled, setAlphaDiagnosticsEnabled] = useState(
    () => window.GNSynthAndroid?.isAlphaDiagnosticsEnabled?.() ?? false,
  );
  function chooseAlphaDiagnostics(enabled: boolean) {
    setAlphaDiagnosticsEnabled(window.GNSynthAndroid?.setAlphaDiagnosticsEnabled?.(enabled) ?? false);
  }
  const [alphaStartupReport, setAlphaStartupReport] = useState<AlphaStartupReport | null>(null);
  function saveUserName(value: string) {
    const name = value.trim().slice(0, maxUserNameLength);
    localStorage.setItem(appUserNameKey, name);
    setUserName(name);
    setNamePromptOpen(false);
  }
  useEffect(() => {
    if (userName && alphaDiagnosticsEnabled) {
      window.GNSynthAndroid?.reportUserName?.(userName);
    }
  }, [userName, alphaDiagnosticsEnabled]);
  const [preferencesPrepared, setPreferencesPrepared] = useState(false);
  const [preferencesMenuOpen, setPreferencesMenuOpen] = useState(false);
  const [preferencesTab, setPreferencesTab] = useState<keyof typeof preferenceSections>("general");
  const [visitedPreferencesTabs, setVisitedPreferencesTabs] = useState<(keyof typeof preferenceSections)[]>(["general"]);

  function openPreferencesTab(tab: keyof typeof preferenceSections) {
    setPreferencesTab(tab);
    setVisitedPreferencesTabs(visited => visited.includes(tab) ? visited : [...visited, tab]);
    setPreferencesMenuOpen(false);
  }
  const [playedSongsOpen, setPlayedSongsOpen] = useState(false);
  const confirmOverlayRef = useRef<HTMLDivElement>(null);
  const playedSongsDialogRef = useRef<HTMLDialogElement>(null);
  const [playedSongs, setPlayedSongs] = useState<PlayedSong[] | null>(null);
  const [playedSongsError, setPlayedSongsError] = useState("");
  const [selectedPlayedSong, setSelectedPlayedSong] = useState<number | null>(null);
  const [audioDevices, setAudioDevices] = useState<AudioOutputDevice[]>([]);
  const [midiOutputDevices, setMidiOutputDevices] = useState<MidiOutputDevice[]>([]);
  const [midiOutputLevel, setMidiOutputLevel] = useState<boolean | null>(null);
  const [midiOutputLevelBusy, setMidiOutputLevelBusy] = useState(false);
  const [midiOutputLevelError, setMidiOutputLevelError] = useState("");

  async function updateMidiOutputLevel(enabled: boolean) {
    setMidiOutputLevelBusy(true);
    setMidiOutputLevelError("");
    try {
      await invoke("set_midi_output_level", { enabled });
      setMidiOutputLevel(enabled);
    } catch (error) {
      setMidiOutputLevelError(String(error));
    } finally {
      setMidiOutputLevelBusy(false);
    }
  }

  const [forceMidiOut, setForceMidiOut] = useState<ForceMidiOut | null>(null);
  const [forceMidiOutBusy, setForceMidiOutBusy] = useState(false);
  const [forceMidiOutError, setForceMidiOutError] = useState("");

  async function promptDisableForceMidiOut() {
    try {
      const confirmed = await ask("Unlock MIDI output selection for all detected bass and percussion channels?", {
        title: "Force MIDI Out",
        okLabel: "Disable MIDI Force Out",
        cancelLabel: "Cancel",
      });
      if (confirmed) await updateForceMidiOut({ enabled: false });
    } catch (error) {
      setMessage(`Could not open the Force MIDI Out prompt. ${String(error)}`);
    }
  }

  async function updateForceMidiOut(patch: Partial<ForceMidiOut>) {
    if (!forceMidiOut || forceMidiOutBusy) return;
    const settings = { ...forceMidiOut, ...patch };
    setForceMidiOutBusy(true);
    setForceMidiOutError("");
    try {
      await invoke("set_force_midi_out", { settings });
      setForceMidiOut(settings);
    } catch (error) {
      setForceMidiOutError(String(error));
      setMessage(`Could not change Force MIDI Out. ${String(error)}`);
    } finally {
      setForceMidiOutBusy(false);
    }
  }

  const [midiOutputLoading, setMidiOutputLoading] = useState(false);
  const [virtualMidiEnabled, setVirtualMidiEnabled] = useState<boolean | null>(null);
  const [virtualMidiBusy, setVirtualMidiBusy] = useState(false);
  const [virtualMidiMessage, setVirtualMidiMessage] = useState("");
  const [wifiMidiOutputs, setWifiMidiOutputs] = useState<WifiMidiSettings[]>([]);
  const [wifiMidiError, setWifiMidiError] = useState("");
  useEffect(() => {
    if (!window.GNSynthAndroid) return;
    let active = true;
    const timer = window.setInterval(() => {
      void invoke<MidiOutputDevice[]>("list_midi_output_devices").then(devices => {
        if (!active) return;
        setMidiOutputDevices(previous => previous.length === devices.length &&
          previous.every((device, index) => device.id === devices[index].id && device.name === devices[index].name)
          ? previous : devices);
      }).catch(() => {});
    }, 2000);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, []);
  const [mainDeviceId, setMainDeviceId] = useState(() => localStorage.getItem("pixel-synth-main-output") ?? "");
  const [monitorDeviceId, setMonitorDeviceId] = useState(() => localStorage.getItem("pixel-synth-monitor-output") ?? "");
  const [audioOutputMode, setAudioOutputMode] = useState<AudioOutputMode>(() =>
    localStorage.getItem("pixel-synth-audio-output-mode") === "advanced" ? "advanced" : "automatic");
  const advancedAudio = audioOutputMode === "advanced";
  const [audioDeviceError, setAudioDeviceError] = useState("");
  const [audioDeviceApplying, setAudioDeviceApplying] = useState(false);
  const audioRefreshDialogRef = useRef<HTMLDialogElement>(null);
  const fileOperationDialogRef = useRef<HTMLDialogElement>(null);
  const fileOperationPendingRef = useRef(false);
  const [fileOperationTitle, setFileOperationTitle] = useState("");
  useEffect(() => {
    const dialog = fileOperationDialogRef.current;
    if (!dialog) return;
    if (fileOperationTitle && !dialog.open) dialog.showModal();
    if (!fileOperationTitle && dialog.open) dialog.close();
  }, [fileOperationTitle]);
  useEffect(() => {
    if (!advancedAudio || !window.GNSynthAndroid || !preferencesOpen || preferencesTab !== "audio" || audioDeviceApplying) return;
    let active = true;
    let timer: number;
    async function updateOutputs() {
      try {
        const devices = await invoke<AudioOutputDevice[]>("list_audio_output_devices");
        if (active) setAudioDevices(devices);
      } catch {
        // Keep the last list if a device changes during enumeration.
      } finally {
        if (active) timer = window.setTimeout(() => void updateOutputs(), 2000);
      }
    }
    void updateOutputs();
    return () => { active = false; window.clearTimeout(timer); };
  }, [advancedAudio, preferencesOpen, preferencesTab, audioDeviceApplying]);
  const [mainOutputDelayMs, setMainOutputDelayMs] = useState(0);
  const [monitorOutputDelayMs, setMonitorOutputDelayMs] = useState(0);
  const [midiTimingTrimMs, setMidiTimingTrimMs] = useState(0);
  const [midiAudioLatencyMs, setMidiAudioLatencyMs] = useState(0);
  const [midiTimingReady, setMidiTimingReady] = useState(false);
  useEffect(() => {
    if (!preferencesOpen || preferencesTab !== "midi") return;
    let active = true;
    let first = true;
    const refreshTiming = async () => {
      try {
        const timing = await invoke<{ trimMs: number; audioLatencyMs: number }>("get_midi_output_timing");
        if (!active) return;
        if (first) {
          setMidiTimingTrimMs(timing.trimMs);
          setMidiTimingReady(true);
          first = false;
        }
        setMidiAudioLatencyMs(timing.audioLatencyMs);
      } catch { /* Timing may be unavailable while the engine is being reset. */ }
    };
    void refreshTiming();
    const timer = window.setInterval(refreshTiming, 1000);
    return () => { active = false; window.clearInterval(timer); setMidiTimingReady(false); };
  }, [preferencesOpen, preferencesTab]);
  const [beatAdvanceMs, setBeatAdvanceMs] = useState(() => { const saved = Number(localStorage.getItem("pixel-synth-beat-advance-ms")); return Number.isFinite(saved) ? Math.min(250, Math.max(0, saved)) : 0; });
  const [mainOutputPercent, setMainOutputPercent] = useState(() => { const v = Number(localStorage.getItem("pixel-synth-main-output-percent")); return Number.isFinite(v) && localStorage.getItem("pixel-synth-main-output-percent") !== null ? Math.min(100, Math.max(0, v)) : 100; });
  const [monitorOutputPercent, setMonitorOutputPercent] = useState(() => { const v = Number(localStorage.getItem("pixel-synth-monitor-output-percent")); return Number.isFinite(v) && localStorage.getItem("pixel-synth-monitor-output-percent") !== null ? Math.min(100, Math.max(0, v)) : 100; });
  const [monitorModeEnabled, setMonitorModeEnabled] = useState(() => localStorage.getItem("pixel-synth-monitor-mode") !== "false");
  const [metronomeEnabled, setMetronomeEnabled] = useState(() => localStorage.getItem("pixel-synth-monitor-metronome") === "true");
  const metronomeSettingsRef = useRef<HTMLDialogElement>(null);
  const [metronomeVolume, setMetronomeVolume] = useState(() => { const saved = Number(localStorage.getItem("pixel-synth-monitor-metronome-volume") ?? 100); return Number.isFinite(saved) ? Math.min(100, Math.max(0, saved)) : 100; });
  const metronomeEnabledRef = useRef(advancedAudio && metronomeEnabled);
  const metronomeSchedulerEnabledRef = useRef(false);
  const beatAdvanceRef = useRef(0);
  useEffect(() => { beatAdvanceRef.current = beatAdvanceMs; }, [beatAdvanceMs]);
  useEffect(() => { metronomeEnabledRef.current = advancedAudio && metronomeEnabled; localStorage.setItem("pixel-synth-monitor-metronome", String(metronomeEnabled)); }, [advancedAudio, metronomeEnabled]);
  const [outputDelaysReady, setOutputDelaysReady] = useState(false);
  const audioDeviceDesiredRef = useRef({
    main: localStorage.getItem("pixel-synth-main-output") ?? "",
    monitor: localStorage.getItem("pixel-synth-monitor-output") ?? "",
  });
  const audioDeviceAppliedRef = useRef({ ...audioDeviceDesiredRef.current });
  const audioDeviceApplyQueueRef = useRef<Promise<void>>(Promise.resolve());
  const audioDeviceApplySequenceRef = useRef(0);
  const audioEngineReadyRef = useRef(false);
  const audioRecoveryAttemptedRef = useRef(false);
  const audioRecoveryRunningRef = useRef(false);
  const [songKey, setSongKey] = useState("");
  const [chordTimeline, setChordTimeline] = useState<MidiChordCue[]>([]);
  const [message, setMessage] = useState("Engine not initialized");
  const [toastMessages, setToastMessages] = useState<{ id: number; text: string }[]>([]);
  const toastSequenceRef = useRef(0);
  const [busy, setBusy] = useState(false);
  const lastToastMessage = useRef("");
  const showToast = useCallback((text: string) => {
    const id = ++toastSequenceRef.current;
    setToastMessages(current => [...current.slice(-2), { id, text }]);
    window.setTimeout(() => setToastMessages(current => current.filter(toast => toast.id !== id)), 5200);
  }, []);
  useEffect(() => {
    const previous = lastToastMessage.current;
    lastToastMessage.current = message;
    if (!toastEnabled || !message || message === previous) return;
    showToast(message);
  }, [message, toastEnabled, showToast]);

  const [startupLoading, setStartupLoading] = useState(true);
  const [startupSplashVisible, setStartupSplashVisible] = useState(true);
  const [starterLibraryInstalled, setStarterLibraryInstalled] = useState<boolean | null>(null);
  const [starterLibraryProgress, setStarterLibraryProgress] = useState(
    () => window.GNSynthAndroid?.getStarterDownloadPercent?.() ?? -1
  );
  const [starterLibraryPhase, setStarterLibraryPhase] = useState<"idle" | "downloading" | "cancelling" | "indexing">("idle");
  const [starterLibraryStatus, setStarterLibraryStatus] = useState("");
  const starterLibraryDownloadInProgress = useRef(false);
  const starterLibraryOfferShown = useRef(false);

  const downloadStarterLibrary = useCallback(async () => {
    if (starterLibraryDownloadInProgress.current) return;
    starterLibraryDownloadInProgress.current = true;
    setStarterLibraryProgress(Math.max(0, window.GNSynthAndroid?.getStarterDownloadPercent?.() ?? 0));
    setStarterLibraryStatus("");
    setStarterLibraryPhase("downloading");
    try {
      const archivePath = await requestAndroidPicker("downloadStarterLibrary");
      if (!archivePath) {
        setStarterLibraryStatus("");
        return;
      }
      setStarterLibraryPhase("indexing");
      await invoke("index_starter_library", { archivePath, restore: true });
      const library = await invoke<IndexedLibrary>("get_indexed_library");
      setLibraryIndex(library);
      setStarterLibraryInstalled(true);
      setStarterLibraryStatus("The starter library is ready.");
      showToast("The starter MIDI library is ready.");
    } catch (error) {
      setStarterLibraryStatus(String(error));
      showToast("Could not install the starter MIDI library.");
    } finally {
      starterLibraryDownloadInProgress.current = false;
      setStarterLibraryProgress(window.GNSynthAndroid?.getStarterDownloadPercent?.() ?? -1);
      setStarterLibraryPhase("idle");
    }
  }, [showToast]);

  useEffect(() => {
    window.__gnsynthStarterLibraryProgress = setStarterLibraryProgress;
    return () => { delete window.__gnsynthStarterLibraryProgress; };
  }, []);

  useEffect(() => {
    const preference = "gnsynth-starter-library-offer-seen";
    if (!window.GNSynthAndroid || startupSplashVisible || namePromptOpen ||
        starterLibraryInstalled !== false || starterLibraryOfferShown.current ||
        localStorage.getItem(preference)) return;
    starterLibraryOfferShown.current = true;
    void ask("Download the stock GNSynth MIDI library (504 MB)? You can also download it later from Preferences → MIDI Library.", {
      title: "Starter MIDI Library",
      okLabel: "Download",
      cancelLabel: "Not now",
    }).then(accepted => {
      localStorage.setItem(preference, "true");
      if (accepted) {
        showToast("Downloading the starter MIDI library. View progress in Preferences → MIDI Library.");
        void downloadStarterLibrary();
      }
    }).catch(() => {
      starterLibraryOfferShown.current = false;
    });
  }, [downloadStarterLibrary, namePromptOpen, showToast, starterLibraryInstalled, startupSplashVisible]);
  const [installedVersion, setInstalledVersion] = useState("");
  const [availableUpdate, setAvailableUpdate] = useState<AndroidUpdate | null>(null);
  const [updateStatus, setUpdateStatus] = useState("");
  const [updating, setUpdating] = useState(false);
  const [updateDownload, setUpdateDownload] = useState<{ id: string; received: number; total: number; cancelling: boolean } | null>(null);
  const updateCheckInProgress = useRef(false);
  const lastUpdateCheck = useRef(0);
  const promptedUpdate = useRef<number | null>(null);
  const cancelledUpdate = useRef<number | null>(null);
  useEffect(() => {
    window.__gnsynthUpdateProgress = (id, received, total) => {
      if (Number.isFinite(received) && Number.isFinite(total) && total > 0) {
        setUpdateDownload(current => current?.id === id && !current.cancelling
          ? { ...current, received: Math.max(0, Math.min(received, total)), total } : current);
      }
    };
    window.__gnsynthUpdateDownloadFinished = id => setUpdateDownload(current => current?.id === id ? null : current);
    return () => {
      delete window.__gnsynthUpdateProgress;
      delete window.__gnsynthUpdateDownloadFinished;
    };
  }, []);
  const installUpdate = useCallback(async (knownUpdate?: AndroidUpdate, automatic = false) => {
    if (updateCheckInProgress.current) return;
    updateCheckInProgress.current = true;
    setUpdating(true);
    try {
      let update = knownUpdate;
      if (!update) {
        lastUpdateCheck.current = Date.now();
        setUpdateStatus("Checking for updates…");
        const version = await getVersion();
        setInstalledVersion(version);
        update = (await checkAndroidUpdate(version)) ?? undefined;
        setAvailableUpdate(update ?? null);
        if (!update) {
          setUpdateStatus("You’re up to date.");
          return;
        }
      }
      const { assetId, version, tag, size, digest } = update;
      if (automatic && cancelledUpdate.current === assetId) {
        setUpdateStatus(`Version ${version} is available.`);
        return;
      }
      if (automatic && promptedUpdate.current === assetId) {
        setUpdateStatus(`Version ${version} is ready to install.`);
        return;
      }
      setUpdateStatus(`Preparing version ${version}…`);
      const result = await requestAndroidResult((bridge, callbackId) => {
        if (bridge.cancelAppUpdate) setUpdateDownload({ id: callbackId, received: 0, total: size, cancelling: false });
        bridge.installUpdate(callbackId, tag, assetId, size, digest);
      });
      if (result === "cancelled") {
        cancelledUpdate.current = assetId;
        setUpdateStatus("Update download cancelled.");
        return;
      }
      cancelledUpdate.current = null;
      if (result !== "ready") promptedUpdate.current = assetId;
      else lastUpdateCheck.current = 0;
      setUpdateStatus(`Version ${version} is ready to install.`);
    } catch (error) {
      setUpdateStatus(error instanceof Error ? error.message : "Could not prepare the update. Try again later.");
    } finally {
      setUpdateDownload(null);
      updateCheckInProgress.current = false;
      setUpdating(false);
    }
  }, []);
  const updatePercent = updateDownload && updateDownload.total > 0
    ? Math.floor(updateDownload.received / updateDownload.total * 100) : 0;
  const updateDownloadControls = updateDownload && <div className="update-download-progress">
    <div className="update-download-meter">
      <label htmlFor="app-update-progress">{updateDownload.cancelling ? "Cancelling update…"
        : updateDownload.received >= updateDownload.total ? "Verifying update…"
        : `Downloading update · ${updatePercent}%`}</label>
      <progress id="app-update-progress" max={updateDownload.total} value={updateDownload.received} />
      <small>{(updateDownload.received / 1_000_000).toFixed(1)} of {(updateDownload.total / 1_000_000).toFixed(1)} MB</small>
    </div>
    <button type="button" className="btn" disabled={updateDownload.cancelling} onClick={() => {
      if (window.GNSynthAndroid?.cancelAppUpdate?.(updateDownload.id)) {
        setUpdateDownload(current => current?.id === updateDownload.id ? { ...current, cancelling: true } : current);
      }
    }}>Cancel</button>
  </div>;

  useEffect(() => {
    if (!window.GNSynthAndroid || startupSplashVisible || namePromptOpen) return;
    const check = () => {
      if (!document.hidden && Date.now() - lastUpdateCheck.current >= 5 * 60_000) {
        void installUpdate(undefined, true);
      }
    };
    check();
    const interval = window.setInterval(check, 15 * 60_000);
    document.addEventListener("visibilitychange", check);
    return () => {
      window.clearInterval(interval);
      document.removeEventListener("visibilitychange", check);
    };
  }, [installUpdate, namePromptOpen, startupSplashVisible]);
  const [startupStep, setStartupStep] = useState("Starting up…");
  const [playbackStopped, setPlaybackStopped] = useState(false);
  const [channels, setChannels] = useState<MixerChannel[]>(defaultChannels);
  const [lockedMixerSongs, setLockedMixerSongs] = useState(() => {
    try {
      const saved: unknown = JSON.parse(localStorage.getItem("gnsynth-locked-mixer-songs") ?? "[]");
      return new Set<string>(Array.isArray(saved) ? saved.filter((path): path is string => typeof path === "string") : []);
    } catch {
      return new Set<string>();
    }
  });
  const mixerLocked = lockedMixerSongs.has(songKey);

  useEffect(() => {
    localStorage.setItem("gnsynth-locked-mixer-songs", JSON.stringify([...lockedMixerSongs]));
  }, [lockedMixerSongs]);

  function setSongMixerLocked(path: string, locked: boolean) {
    if (!path) return;
    setLockedMixerSongs(current => {
      if (current.has(path) === locked) return current;
      const next = new Set(current);
      if (locked) next.add(path);
      else next.delete(path);
      return next;
    });
  }
  const [liveChannelMix, setLiveChannelMix] = useState<{ songKey: string; values: ([number, number] | null)[] } | null>(null);
  const [eqChannelIndex, setEqChannelIndex] = useState<number | null>(null);
  const eqDialogRef = useRef<HTMLDialogElement>(null);
  const eqZoomOrigin = useRef<DOMRect | null>(null);
  const eqZoomAnimation = useRef<Animation | null>(null);
  const eqChannel = eqChannelIndex === null ? null : channels[eqChannelIndex];
  useLayoutEffect(() => {
    const dialog = eqDialogRef.current;
    if (eqChannelIndex === null || !dialog || dialog.open) return;
    const origin = eqZoomOrigin.current;
    eqZoomOrigin.current = null;
    dialog.showModal();
    if (!origin || window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;

    const bounds = dialog.getBoundingClientRect();
    const x = origin.left + origin.width / 2 - (bounds.left + bounds.width / 2);
    const y = origin.top + origin.height / 2 - (bounds.top + bounds.height / 2);
    const scale = Math.min(origin.width / bounds.width, origin.height / bounds.height);
    const zoom = dialog.animate([
      { transform: `translate(${x}px, ${y}px) scale(${scale})`, opacity: 0.4 },
      { transform: "none", opacity: 1 },
    ], { duration: 220, easing: "cubic-bezier(.2,.75,.25,1)", fill: "both" });
    eqZoomAnimation.current = zoom;
    return () => {
      eqZoomAnimation.current = null;
      zoom.cancel();
    };
  }, [eqChannelIndex]);

  function closeChannelEq() {
    const dialog = eqDialogRef.current;
    if (!dialog?.open) return;
    const zoom = eqZoomAnimation.current;
    if (!zoom || window.matchMedia("(prefers-reduced-motion: reduce)").matches) {
      dialog.close();
      return;
    }
    if (zoom.onfinish) return;
    zoom.onfinish = () => {
      if (eqZoomAnimation.current === zoom && dialog.open) dialog.close();
    };
    zoom.reverse();
  }
  const [mobileMixerChannel, setSelectedMobileMixerChannel] = useState<number | null>(null);
  const [exitingMixerChannel, setExitingMixerChannel] = useState<number | null>(null);
  const [isLandscape, setIsLandscape] = useState(() => window.matchMedia("(orientation: landscape)").matches);
  const [panelsBelowNavigation, setPanelsBelowNavigation] = useState(() => window.matchMedia("(max-width: 900px)").matches);
  useEffect(() => {
    const orientation = window.matchMedia("(orientation: landscape)");
    const syncOrientation = () => setIsLandscape(orientation.matches);
    syncOrientation();
    orientation.addEventListener("change", syncOrientation);
    return () => orientation.removeEventListener("change", syncOrientation);
  }, []);
  useEffect(() => {
    const compactLayout = window.matchMedia("(max-width: 900px)");
    const syncLayout = () => setPanelsBelowNavigation(compactLayout.matches);
    syncLayout();
    compactLayout.addEventListener("change", syncLayout);
    return () => compactLayout.removeEventListener("change", syncLayout);
  }, []);
  const desktopLayout = !window.GNSynthAndroid || !panelsBelowNavigation;
  const [desktopMixerExpanded, setDesktopMixerExpanded] = useState(true);
  const desktopMixerPresent = useExitPresence(desktopMixerExpanded, 260);
  const androidLandscape = !desktopLayout && isLandscape;
  const panicInPlayerControls = panelsBelowNavigation && !isLandscape;
  const selectedMobileMixerChannel = mobileMixerChannel ?? (androidLandscape ? channels[0]?.channel ?? null : null);
  const displayedMixerChannel = selectedMobileMixerChannel ?? exitingMixerChannel;
  const mobileStripTouchStartRef = useRef<{ x: number; y: number } | null>(null);
  const mixerTilePress = useRef<{ pointerId: number; channel: number; x: number; y: number; timer: number; held: boolean } | null>(null);
  const suppressMixerGridClick = useRef(false);
  const [momentarySolo, setMomentarySolo] = useState<number | null>(null);
  const momentarySoloQueue = useRef(Promise.resolve());
  const applyMomentarySolo = useCallback((channel: number | null) => {
    setMomentarySolo(channel);
    momentarySoloQueue.current = momentarySoloQueue.current
      .then(() => invoke<void>("set_momentary_solo", { channel }))
      .catch(error => setMessage(`Hold-to-solo failed: ${String(error)}`));
  }, []);

  const cancelMixerTilePress = useCallback(() => {
    const press = mixerTilePress.current;
    if (!press) return;
    mixerTilePress.current = null;
    window.clearTimeout(press.timer);
    if (press.held) {
      suppressMixerGridClick.current = true;
      applyMomentarySolo(null);
    }
  }, [applyMomentarySolo]);

  useEffect(() => {
    window.addEventListener("blur", cancelMixerTilePress);
    document.addEventListener("visibilitychange", cancelMixerTilePress);
    return () => {
      window.removeEventListener("blur", cancelMixerTilePress);
      document.removeEventListener("visibilitychange", cancelMixerTilePress);
      cancelMixerTilePress();
    };
  }, [cancelMixerTilePress]);

  function startMixerTilePress(event: ReactPointerEvent<HTMLButtonElement>, channel: number) {
    if (!event.isPrimary || event.button !== 0) return;
    cancelMixerTilePress();
    event.currentTarget.setPointerCapture(event.pointerId);
    suppressMixerGridClick.current = false;
    mixerTilePress.current = {
      pointerId: event.pointerId,
      channel,
      x: event.clientX,
      y: event.clientY,
      held: false,
      timer: window.setTimeout(() => {
        const press = mixerTilePress.current;
        if (!press) return;
        press.held = true;
        applyMomentarySolo(press.channel);
      }, 450),
    };
  }

  function stopMixerTilePress(event: ReactPointerEvent<HTMLButtonElement>) {
    if (mixerTilePress.current?.pointerId === event.pointerId) cancelMixerTilePress();
  }

  function moveMixerTilePress(event: ReactPointerEvent<HTMLButtonElement>) {
    const press = mixerTilePress.current;
    if (press?.pointerId !== event.pointerId || press.held) return;
    if (Math.hypot(event.clientX - press.x, event.clientY - press.y) > 10) {
      suppressMixerGridClick.current = true;
      cancelMixerTilePress();
    }
  }

  function finishMixerTilePress(event: ReactPointerEvent<HTMLButtonElement>) {
    const press = mixerTilePress.current;
    if (press?.pointerId !== event.pointerId) return;
    cancelMixerTilePress();
    if (press.held || event.pointerType !== "touch") return;
    suppressMixerGridClick.current = true;
    // WebView can suppress the click immediately after a strip-dismiss swipe.
    if (Math.hypot(event.clientX - press.x, event.clientY - press.y) <= 10) selectMixerChannel(press.channel);
  }

  useEffect(() => {
    if (exitingMixerChannel === null) return;
    const timer = window.setTimeout(() => setExitingMixerChannel(null), 220);
    return () => window.clearTimeout(timer);
  }, [exitingMixerChannel]);

  function closeMixerChannel() {
    if (selectedMobileMixerChannel !== null && !window.matchMedia("(prefers-reduced-motion: reduce)").matches) {
      setExitingMixerChannel(selectedMobileMixerChannel);
    }
    setSelectedMobileMixerChannel(null);
  }

  function selectMixerChannel(channel: number) {
    if (!androidLandscape && selectedMobileMixerChannel === channel) {
      closeMixerChannel();
      return;
    }
    setExitingMixerChannel(null);
    setSelectedMobileMixerChannel(channel);
  }
  // Do not let the autosaver run against the previous song key while a new
  // song's mixer profile is being restored.
  const [mixerProfileReady, setMixerProfileReady] = useState(false);
  const mixerSaveQueueRef = useRef<Promise<unknown>>(Promise.resolve());
  const mixerSaveTimerRef = useRef<number | null>(null);
  const playbackSaveQueueRef = useRef<Promise<unknown>>(Promise.resolve());
  const playbackSaveTimerRef = useRef<number | null>(null);
  const mixerProfileSnapshot = useRef({ key: "", value: "" });
  const playbackProfileSnapshot = useRef({ key: "", value: "" });
  const meterPollBusy = useRef(false);
  const mixerSectionRef = useRef<HTMLElement>(null);
  const playbackDockRef = useRef<HTMLElement>(null);
  const beatIndicatorRef = useRef<HTMLDivElement>(null);
  const dockProgressRef = useRef<HTMLSpanElement>(null);
  const lyricsViewportRef = useRef<HTMLDivElement>(null);
  const mainLyricSlot = useRef<HTMLDivElement>(null);
  const sectionLyricSlot = useRef<HTMLDivElement>(null);
  const [currentLyricHost] = useState(() => {
    const element = document.createElement("div");
    element.className = "live-lyric-lines";
    return element;
  });
  const liveLyricsRef = useRef<LiveLyrics | null>(null);
  const sectionTouchRef = useRef<SectionTouch | null>(null);
  const suppressSectionSwipeClick = useRef(false);

  useLayoutEffect(() => {
    const dock = playbackDockRef.current;
    const shell = dock?.parentElement;
    if (!dock || !shell) return;
    const measureDock = () => shell.style.setProperty("--playback-dock-height", `${dock.offsetHeight}px`);
    const observer = new ResizeObserver(measureDock);
    observer.observe(dock, { box: "border-box" });
    measureDock();
    return () => {
      observer.disconnect();
      shell.style.removeProperty("--playback-dock-height");
    };
  }, []);

  const [mobileDrawer, setActiveMobileDrawer] = useState<"mixer" | "playlist" | "controls" | null>(null);
  const drawerScrim = panelsBelowNavigation ? null : mobileDrawer;
  useEffect(() => {
    if (desktopLayout && (mobileDrawer === "mixer" || mobileDrawer === "playlist")) setActiveMobileDrawer(null);
  }, [desktopLayout, mobileDrawer]);
  const [closingDrawer, setClosingDrawer] = useState<"mixer" | "playlist" | null>(null);
  const mixerStripVisible = displayedMixerChannel !== null;
  useLayoutEffect(() => {
    if (mobileDrawer !== "mixer" || !mixerStripVisible) return;
    const mixer = mixerSectionRef.current;
    const grid = mixer?.querySelector<HTMLElement>(".mobile-channel-selector");
    const strip = mixer?.querySelector<HTMLElement>(".mobile-mixer-editor.is-open");
    if (!grid || !strip) return;

    const measure = () => {
      const parent = strip.offsetParent;
      const overlap = parent && getComputedStyle(strip).position === "absolute"
        ? grid.getBoundingClientRect().bottom - (parent.getBoundingClientRect().top + strip.offsetTop)
        : 0;
      grid.style.setProperty("--mixer-strip-overlap", `${Math.max(0, overlap)}px`);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(grid);
    observer.observe(strip);
    return () => {
      observer.disconnect();
      grid.style.removeProperty("--mixer-strip-overlap");
    };
  }, [mobileDrawer, mixerStripVisible, isLandscape]);

  const mixerScrollBeforeStrip = useRef<number | null>(null);
  useLayoutEffect(() => {
    if (mobileDrawer !== "mixer") {
      mixerScrollBeforeStrip.current = null;
      return;
    }
    const mixer = mixerSectionRef.current;
    const grid = mixer?.querySelector<HTMLElement>(".mobile-channel-selector");
    const strip = mixer?.querySelector<HTMLElement>(".mobile-mixer-editor.is-open");
    if (!grid) return;

    const start = grid.scrollTop;
    const stripStyle = strip ? getComputedStyle(strip) : null;
    let target = start;
    if (selectedMobileMixerChannel === null) {
      target = mixerScrollBeforeStrip.current ?? start;
      mixerScrollBeforeStrip.current = null;
    } else {
      const tile = grid.querySelector<HTMLElement>(".channel-tile.is-selected");
      if (!tile || !strip) return;
      mixerScrollBeforeStrip.current ??= start;
      const gridBounds = grid.getBoundingClientRect();
      const tileBounds = tile.getBoundingClientRect();
      // Measure the strip at its final position, before the slide translation.
      const stripTop = stripStyle?.position === "absolute" && strip.offsetParent
        ? strip.offsetParent.getBoundingClientRect().top + strip.offsetTop
        : gridBounds.bottom;
      const visibleBottom = Math.min(stripTop, gridBounds.bottom);
      if (tileBounds.bottom > visibleBottom) {
        target += tileBounds.bottom - visibleBottom + 8;
      } else if (tileBounds.top < gridBounds.top) {
        target += tileBounds.top - gridBounds.top - 8;
      }
    }

    target = Math.max(0, Math.min(target, grid.scrollHeight - grid.clientHeight));
    if (target === start) return;
    const duration = Number.parseFloat(stripStyle?.animationDuration ?? "0") * 1000;
    if (!duration || stripStyle?.animationName === "none" ||
      window.matchMedia("(prefers-reduced-motion: reduce)").matches) {
      grid.scrollTop = target;
      return;
    }

    const timing = new KeyframeEffect(null, [], {
      duration,
      easing: stripStyle?.animationTimingFunction,
      fill: "both",
    });
    const animation = new Animation(timing, document.timeline);
    animation.play();
    let frame: number;
    const scroll = () => {
      const progress = timing.getComputedTiming().progress ?? 0;
      grid.scrollTop = start + (target - start) * progress;
      if (progress < 1) frame = requestAnimationFrame(scroll);
    };
    frame = requestAnimationFrame(scroll);
    return () => {
      cancelAnimationFrame(frame);
      animation.cancel();
    };
  }, [mobileDrawer, selectedMobileMixerChannel, isLandscape]);

  useEffect(() => {
    if (!closingDrawer) return;
    // Clear the exit layout if the transition is interrupted by a viewport change.
    const timer = window.setTimeout(() => setClosingDrawer(null), 220);
    return () => window.clearTimeout(timer);
  }, [closingDrawer]);

  function setMobileDrawer(next: typeof mobileDrawer) {
    if (!next && !mobileDrawer) return;
    if (next !== "mixer") cancelMixerTilePress();
    if (next && panelsBelowNavigation) {
      setSongLibraryOpen(false);
      setQueueOpen(false);
    }
    const animate = window.matchMedia("(max-width: 900px) and (prefers-reduced-motion: no-preference)").matches;
    setClosingDrawer(!next && animate && (mobileDrawer === "mixer" || mobileDrawer === "playlist") ? mobileDrawer : null);
    setActiveMobileDrawer(next);
  }

  function finishDrawerClose(drawer: "mixer" | "playlist", event: React.TransitionEvent<HTMLElement>) {
    if (event.target === event.currentTarget && event.propertyName === "transform" && closingDrawer === drawer) {
      setClosingDrawer(null);
    }
  }

  function drawerClass(drawer: "mixer" | "playlist") {
    if (closingDrawer === drawer) return "mobile-drawer-visible is-drawer-closing";
    return mobileDrawer === drawer ? "mobile-drawer-visible" : "";
  }
  const [songQueue, setSongQueue] = useState<string[]>([]);
  const queueNavRef = useRef<HTMLButtonElement>(null);
  const playlistNavRef = useRef<HTMLButtonElement>(null);
  const [queueOpen, setQueueOpen] = useState(false);
  const [songLibraryOpen, setSongLibraryOpen] = useState(false);
  const [sectionSlide, setSectionSlide] = useState<{ from: NavigationSection; to: NavigationSection; forward: boolean; finished: boolean } | null>(null);
  const activeNavigationSection: NavigationSection | null = songLibraryOpen ? "library" : queueOpen ? "queue" : mobileDrawer;
  const runningSectionSlide = sectionSlide?.to === activeNavigationSection && !sectionSlide.finished ? sectionSlide : null;
  useEffect(() => {
    if (!sectionSlide || sectionSlide.finished) return;
    const timer = window.setTimeout(() => setSectionSlide({ ...sectionSlide, finished: true }), 220);
    return () => window.clearTimeout(timer);
  }, [sectionSlide]);

  function navigateCompactSection(section: NavigationSection) {
    const previous = activeNavigationSection;
    const next = previous === section ? null : section;
    const slide = previous && next && !window.matchMedia("(prefers-reduced-motion: reduce)").matches
      ? { from: previous, to: next, forward: navigationSectionOrder.indexOf(next) > navigationSectionOrder.indexOf(previous), finished: false }
      : null;
    setSectionSlide(slide);
    setMobileDrawer(next === "mixer" || next === "playlist" || next === "controls" ? next : null);
    if (slide && (previous === "mixer" || previous === "playlist")) setClosingDrawer(previous);
    setSongLibraryOpen(next === "library");
    setQueueOpen(next === "queue");
  }

  function sectionSlideDirection(section: NavigationSection) {
    if (!runningSectionSlide) {
      return sectionSlide?.from === section && activeNavigationSection !== section ? "hidden" : undefined;
    }
    if (runningSectionSlide.to === section) return runningSectionSlide.forward ? "enter-right" : "enter-left";
    if (runningSectionSlide.from === section) return runningSectionSlide.forward ? "exit-left" : "exit-right";
  }
  function beginSectionSwipe(event: React.TouchEvent<HTMLElement>) {
    if (event.touches.length !== 1) {
      sectionTouchRef.current = null;
      return;
    }
    suppressSectionSwipeClick.current = false;
    sectionTouchRef.current = null;
    const touch = event.touches[0];
    const target = event.target;
    if (!(target instanceof Element) || target.closest("input, select, textarea, dialog, .playlist-drag-handle, .queue-drag-handle, .app-choice-menu")) return;

    const candidates: SectionSwipe[] = [];
    if (queueOpen && target.closest(".queue-modal-overlay") && !target.closest(".queue-track, button")) {
      candidates.push({ section: "queue", axis: "y", direction: 1, opening: false });
    } else if (panelsBelowNavigation && mobileDrawer === "mixer" && target.closest("#app-mixer")) {
      candidates.push({ section: "mixer", axis: "x", direction: -1, opening: false });
    } else if (panelsBelowNavigation && mobileDrawer === "playlist" && target.closest("#app-playlist")) {
      candidates.push({ section: "playlist", axis: "x", direction: 1, opening: false });
    } else if (panelsBelowNavigation && !activeNavigationSection && target.closest(".workspace-panels") && !target.closest("button, a")) {
      if (target.closest(".lyrics-screen")) candidates.push(
        { section: "library", axis: "y", direction: 1, opening: true },
        { section: "queue", axis: "y", direction: -1, opening: true },
      );
      candidates.push(
        { section: "mixer", axis: "x", direction: 1, opening: true },
        { section: "playlist", axis: "x", direction: -1, opening: true },
      );
    }
    if (candidates.length) sectionTouchRef.current = { x: touch.clientX, y: touch.clientY, id: touch.identifier, candidates };
  }

  function finishSectionSwipe(event: React.TouchEvent<HTMLElement>) {
    const start = sectionTouchRef.current;
    sectionTouchRef.current = null;
    if (!start || event.touches.length) return;
    const touch = Array.from(event.changedTouches).find(item => item.identifier === start.id);
    if (!touch) return;
    const x = touch.clientX - start.x;
    const y = touch.clientY - start.y;
    const swipe = start.candidates.find(candidate => {
      const [primary, cross] = candidate.axis === "x" ? [x, y] : [y, x];
      return primary * candidate.direction >= (candidate.axis === "x" ? 48 : 56) &&
        Math.abs(primary) >= Math.abs(cross) * 1.2;
    });
    if (!swipe) return;
    suppressSectionSwipeClick.current = true;
    if (swipe.section === "library") setSongLibraryOpen(swipe.opening);
    else if (swipe.section === "queue") setQueueOpen(swipe.opening);
    else setMobileDrawer(swipe.opening ? swipe.section : null);
  }

  const queueContentVisible = useExitPresence(queueOpen, 280);
  const [draggingQueueIndex, setDraggingQueueIndex] = useState<number | null>(null);
  const queueDragIndexRef = useRef<number | null>(null);
  const queueListRef = useRef<HTMLDivElement>(null);
  const [info, setInfo] = useState<EngineInfo>({ initialized: false, soundfont_id: null, midi_loaded: false });
  const [engineError, setEngineError] = useState("");
  useEffect(() => {
    localStorage.setItem("pixel-synth-main-output-percent", String(mainOutputPercent));
    localStorage.setItem("pixel-synth-monitor-output-percent", String(monitorOutputPercent));
    if (info.initialized) void invoke("set_output_bus_volumes", { mainPercent: advancedAudio ? mainOutputPercent : 100, monitorPercent: monitorOutputPercent }).catch(error => setMessage(`Output level could not be applied: ${String(error)}`));
  }, [advancedAudio, mainOutputPercent, monitorOutputPercent, info.initialized]);
  useEffect(() => {
    localStorage.setItem("pixel-synth-monitor-mode", String(monitorModeEnabled));
    if (info.initialized) void invoke("set_monitor_mode_enabled", { enabled: monitorModeEnabled }).catch(error => setMessage(`Monitor mode could not be applied: ${String(error)}`));
  }, [monitorModeEnabled, info.initialized]);
  useEffect(() => {
    localStorage.setItem("pixel-synth-monitor-metronome-volume", String(metronomeVolume));
    if (info.initialized) void invoke("set_monitor_metronome", { enabled: advancedAudio && metronomeEnabled, volume: metronomeVolume / 100 }).catch(() => {});
  }, [advancedAudio, metronomeEnabled, metronomeVolume, info.initialized]);
  const [profileState, setProfileState] = useState("No song profile loaded");
  const [lyricsFontSize, setLyricsFontSize] = useState(36);
  const [lyrics, setLyrics] = useState<LiveLyrics>({
    songTitle: "", lyricsAvailable: false, playing: false, currentTick: 0, totalTicks: 0, currentSeconds: 0, totalSeconds: 0,
    currentLine: "", nextLine: "", currentWord: "", currentLineNumber: 0, totalLines: 0, detectedTempo: 120,
    currentWordIndex: null, nextHighlightSeconds: null, nextHighlightKind: null, currentBeat: 1, beatsPerBar: 4, beatElapsedSeconds: 0, beatDurationSeconds: 0.5, channelInstruments: Array(16).fill(""),
  });
  const sectionLyricsDocked = (!desktopLayout && mobileDrawer === "mixer") ||
    (panelsBelowNavigation && !isLandscape && (songLibraryOpen || queueOpen || mobileDrawer === "playlist" || mobileDrawer === "controls"));
  const sectionLyricsPresent = useExitPresence(sectionLyricsDocked, 300);
  const sectionLyricsVisible = sectionLyricsPresent && lyrics.lyricsAvailable;
  const currentLyricFirst = Math.max(1, lyrics.currentLineNumber || 1) % 2 === 1;
  useLayoutEffect(() => {
    const slot = sectionLyricsDocked ? sectionLyricSlot.current : mainLyricSlot.current;
    if (!lyrics.lyricsAvailable || !slot) return;
    const previous = currentLyricHost.parentElement;
    const dock = () => {
      slot.style.removeProperty("min-height");
      currentLyricHost.classList.toggle("in-section-dock", sectionLyricsDocked);
      slot.append(currentLyricHost);
    };
    if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) {
      dock();
      return;
    }

    if (sectionLyricsDocked) {
      dock();
      if (previous === slot) return;
      const slideIn = () => currentLyricHost.animate(
        [{ transform: `translateY(${slot.offsetHeight}px)` }, { transform: "translateY(0)" }],
        { duration: 240, easing: "cubic-bezier(.2,.8,.2,1)" },
      );
      if (previous !== mainLyricSlot.current || !previous?.isConnected) {
        const slide = slideIn();
        return () => slide.cancel();
      }

      // Reserve the dock's height while the same lyric element fades out in the main view.
      slot.style.minHeight = `${slot.offsetHeight}px`;
      currentLyricHost.classList.remove("in-section-dock");
      previous.append(currentLyricHost);
      const fadeOut = currentLyricHost.animate([{ opacity: 1 }, { opacity: 0 }],
        { duration: 90, easing: "ease-in", fill: "forwards" });
      let slide: Animation | undefined;
      fadeOut.onfinish = () => {
        if (!slot.isConnected) return;
        dock();
        fadeOut.cancel();
        slide = slideIn();
      };
      return () => {
        fadeOut.cancel();
        slide?.cancel();
        slot.style.removeProperty("min-height");
      };
    }

    if (!previous?.isConnected || previous !== sectionLyricSlot.current) {
      dock();
      return;
    }
    const slideOut = currentLyricHost.animate(
      [{ transform: "translateY(0)" }, { transform: `translateY(${previous.offsetHeight}px)` }],
      { duration: 220, easing: "ease-in", fill: "forwards" },
    );
    let fadeIn: Animation | undefined;
    slideOut.onfinish = () => {
      if (slot.isConnected) {
        dock();
        fadeIn = currentLyricHost.animate([{ opacity: 0 }, { opacity: 1 }],
          { duration: 140, easing: "ease-out" });
      }
      slideOut.cancel();
    };
    return () => {
      slideOut.cancel();
      fadeIn?.cancel();
    };
  }, [currentLyricHost, lyrics.lyricsAvailable, sectionLyricsDocked]);
  useLayoutEffect(() => {
    const slot = sectionLyricSlot.current;
    const shell = slot?.parentElement;
    if (!sectionLyricsVisible || !shell || !slot) return;
    const measure = () => shell.style.setProperty("--section-lyrics-height", `${slot.offsetHeight}px`);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(slot, { box: "border-box" });
    return () => {
      observer.disconnect();
      shell.style.removeProperty("--section-lyrics-height");
    };
  }, [sectionLyricsVisible]);
  useLayoutEffect(() => () => currentLyricHost.remove(), [currentLyricHost, lyrics.lyricsAvailable]);
  // Keep the opening lyric visible before the first word-highlight event,
  // then follow the active word without scrolling the surrounding page.
  useEffect(() => {
    const viewport = lyricsViewportRef.current;
    if (!viewport) return;
    const activeWord = viewport.querySelector<HTMLElement>(".word-highlight");

    if (!activeWord) {
      // A new song can inherit the previous song's scroll position. Return to
      // the top so its first lyric line is visible immediately at playback start.
      if (viewport.scrollTop > 0) {
        viewport.scrollTo({ top: 0, behavior: "smooth" });
      }
      return;
    }

    const viewportRect = viewport.getBoundingClientRect();
    const wordRect = activeWord.getBoundingClientRect();
    if (wordRect.top < viewportRect.top || wordRect.bottom > viewportRect.bottom) {
      const offset = wordRect.top - viewportRect.top;
      viewport.scrollTo({
        top: Math.max(0, viewport.scrollTop + offset - viewport.clientHeight / 2 + wordRect.height / 2),
        behavior: "smooth",
      });
    }
  }, [lyrics.songTitle, lyrics.currentLine, lyrics.currentWordIndex, lyrics.nextLine]);
  const [serverUrl, setServerUrl] = useState("");
  const lanAddress = serverUrl.match(/https?:\/\/[^\s]+/)?.[0];
  const midiBridgeDownloadUrl = lanAddress && `${lanAddress.replace(/\/$/, "")}/downloads/gn-midi-bridge.apk`;
  const midiBridgeWindowsUrl = lanAddress && `${lanAddress.replace(/\/$/, "")}/downloads/gn-midi-bridge.exe`;
  const [showLanQr, setShowLanQr] = useState(false);
  const [lanQrSvg, setLanQrSvg] = useState("");
  const [preferencesQr, setPreferencesQr] = useState<PreferencesQr | null>(null);
  const [preferencesQrPending, setPreferencesQrPending] = useState(false);
  const [soundfonts, setSoundfonts] = useState<SoundFontEntry[]>([]);
  const enabledSoundfonts = soundfonts.filter(sf => sf.id !== null);
  const [percussionSoundfontPath, setPercussionSoundfontPath] = useState<string | null>(null);
  const percussionSoundfont = enabledSoundfonts.find(sf => sf.path === percussionSoundfontPath);
  useEffect(() => {
    let active = true;
    invoke<string | null>("get_percussion_soundfont").then(path => {
      if (active) setPercussionSoundfontPath(path);
    }).catch(error => {
      if (active) setMessage(`Could not read the percussion SoundFont setting: ${String(error)}`);
    });
    return () => { active = false; };
  }, []);
  const [profiles, setProfiles] = useState<ProfileEntry[]>([]);
  const activeProfileName = profiles.find(profile => profile.active)?.name ?? "Default";
  const [libraryFolder, setLibraryFolder] = useState("");
  const [libraryIndex, setLibraryIndex] = useState<IndexedLibrary>({ directory: "", songs: [], removedSongs: [] });
  const { songs, removedSongs } = libraryIndex;
  const [songSuggestionsEnabled, setSongSuggestionsEnabled] = useState(() => localStorage.getItem("gnsynth-song-suggestions") !== "false");
  const [suggestionIndexVersion, setSuggestionIndexVersion] = useState(0);
  const [songSuggestions, setSongSuggestions] = useState<{ path: string; items: SongSuggestion[] } | null>(null);
  const [dismissedSuggestionsFor, setDismissedSuggestionsFor] = useState<string | null>(null);
  const [mainSuggestionPosition, setMainSuggestionPosition] = useState({ songKey: "", index: 0 });
  const [lastMainSuggestion, setLastMainSuggestion] = useState<{ item: SongSuggestion; hasMore: boolean } | null>(null);
  const [expandedMainSuggestion, setExpandedMainSuggestion] = useState<{ songKey: string; path: string } | null>(null);
  const mainSuggestionInteraction = useRef(0);
  const mainSuggestionsRef = useRef<HTMLElement>(null);
  const suggestionIndexQueue = useRef(Promise.resolve());
  const suggestionRankingQueue = useRef(Promise.resolve());
  useEffect(() => {
    if (startupSplashVisible || !songSuggestionsEnabled || !songs.length) return;
    let active = true;
    const timer = window.setTimeout(() => {
      suggestionIndexQueue.current = suggestionIndexQueue.current.then(async () => {
        if (!active) return;
        try {
          await invoke("prepare_song_suggestions");
          if (active) setSuggestionIndexVersion(version => version + 1);
        } catch (error) {
          if (active) console.warn("Could not index song suggestions", error);
        }
      });
    }, 3000);
    return () => { active = false; window.clearTimeout(timer); };
  }, [startupSplashVisible, songSuggestionsEnabled, songs]);
  useEffect(() => {
    if (!songSuggestionsEnabled || !songKey || songs.length === 0) {
      setSongSuggestions(null);
      return;
    }
    if (startupSplashVisible || busy) return;
    let active = true;
    const timer = window.setTimeout(() => {
      suggestionRankingQueue.current = suggestionRankingQueue.current.then(async () => {
        if (!active) return;
        try {
          const items = await invoke<SongSuggestion[]>("suggest_songs", { songPath: songKey, excluded: songQueue });
          if (active) setSongSuggestions({ path: songKey, items });
        } catch {
          if (active) setSongSuggestions(null);
        }
      });
    }, 1000);
    return () => { active = false; window.clearTimeout(timer); };
  }, [startupSplashVisible, busy, songSuggestionsEnabled, songKey, songs, songQueue, suggestionIndexVersion]);
  const [libraryBrowseOpen, setLibraryBrowseOpen] = useState(false);
  const libraryBrowseDialogRef = useRef<HTMLDialogElement>(null);
  const libraryBrowseScrollRef = useRef<HTMLDivElement>(null);
  const [librarySongEdit, setLibrarySongEdit] = useState<{ path: string; kind: "rename" | "delete" | "reset"; title: string } | null>(null);
  const [savedLibrarySongs, setSavedLibrarySongs] = useState<Set<string>>(new Set());
  useLayoutEffect(() => {
    const dialog = libraryBrowseDialogRef.current;
    if (libraryBrowseOpen && dialog && !dialog.open) dialog.showModal();
  }, [libraryBrowseOpen]);
  useEffect(() => {
    if (!libraryBrowseOpen) return;
    let active = true;
    void invoke<string[]>("list_saved_song_paths")
      .then(paths => { if (active) setSavedLibrarySongs(new Set(paths)); })
      .catch(error => { if (active) setLibraryBrowseStatus(`Could not check saved song settings: ${String(error)}`); });
    return () => { active = false; };
  }, [libraryBrowseOpen]);
  const [libraryBrowseQuery, setLibraryBrowseQuery] = useState("");
  const [libraryBrowsePage, setLibraryBrowsePage] = useState(0);
  const [libraryBrowseStatus, setLibraryBrowseStatus] = useState("");
  const browsedSongs = useMemo(() => {
    if (!libraryBrowseOpen) return [];
    const query = libraryBrowseQuery.trim().toLowerCase();
    return query ? songs.filter(song => `${song.number ?? ""} ${song.title}`.toLowerCase().includes(query)) : songs;
  }, [libraryBrowseOpen, libraryBrowseQuery, songs]);
  const libraryBrowsePageCount = Math.max(1, Math.ceil(browsedSongs.length / libraryBrowsePageSize));
  const visibleLibraryPage = Math.min(libraryBrowsePage, libraryBrowsePageCount - 1);
  useLayoutEffect(() => {
    if (libraryBrowseScrollRef.current) libraryBrowseScrollRef.current.scrollTop = 0;
  }, [libraryBrowseQuery, visibleLibraryPage]);
  const showSmallLibrary = songs.length < 50;
  const [libraryStartupError, setLibraryStartupError] = useState("");
  const [sharedMidiFolder, setSharedMidiFolder] = useState<string | null>(null);
  const [sharedMidiBusy, setSharedMidiBusy] = useState(false);
  const [sharedMidiStatus, setSharedMidiStatus] = useState("");
  const [songSearch, setSongSearch] = useState("");
  const songSearchRef = useRef<HTMLInputElement>(null);
  const [settledSongSearch, setSettledSongSearch] = useState("");
  const [recentLibrarySongs, setRecentLibrarySongs] = useState<SongEntry[] | null>(null);
  const [recentLibraryError, setRecentLibraryError] = useState(false);
  const libraryQuery = songSearch.trim();
  useEffect(() => {
    if (!libraryQuery) {
      setSettledSongSearch("");
      return;
    }
    const timer = window.setTimeout(() => setSettledSongSearch(libraryQuery), 500);
    return () => window.clearTimeout(timer);
  }, [libraryQuery]);
  const songsByPath = useMemo(() => new Map([...removedSongs, ...songs].map(song => [song.path, song])), [songs, removedSongs]);
  const matchingLibrarySongs = useMemo(() => {
    if (!settledSongSearch) return [];
    const query = settledSongSearch.toLowerCase();
    const matches: SongEntry[] = [];
    for (const song of songs) {
      if (`${song.number ?? ""} ${song.title}`.toLowerCase().includes(query)) matches.push(song);
      if (matches.length === 250) break;
    }
    return matches;
  }, [songs, settledSongSearch]);
  const [selectedLibrarySong, setSelectedLibrarySong] = useState<string | null>(null);
  const [playlists, setPlaylists] = useState<PlaylistEntry[]>([]);
  const defaultPlaylistCreationRef = useRef(false);
  const [selectedPlaylist, setSelectedPlaylist] = useState<number | "">("");
  const [playlistSongs, setPlaylistSongs] = useState<string[]>([]);
  const [selectedPlaylistSong, setSelectedPlaylistSong] = useState<string | null>(null);
  const [movingSongPath, setMovingSongPath] = useState<string | null>(null);
  const [playlistContext, setPlaylistContext] = useState<{x:number;y:number;path:string}|null>(null);
  const [draggingPlaylistIndex, setDraggingPlaylistIndex] = useState<number|null>(null);
  const playlistToolsRef = useRef<HTMLDetailsElement>(null);
  const playlistListRef = useRef<HTMLDivElement>(null);
  const playlistDragIndexRef = useRef<number|null>(null);
  const playlistOrderRef = useRef<string[]>([]);
  const [playlistDurations, setPlaylistDurations] = useState<Record<string, number>>({});
  const [playlistAutoplay, setPlaylistAutoplay] = useState(false);
  const [confirmDialog, setConfirmDialog] = useState<{title:string;message:string;confirmLabel?:string;action:()=>Promise<void>;accessId?:string}|null>(null);
  const accessId = confirmDialog?.accessId;
  useEffect(() => {
    if (!accessId) return;
    const timeout = window.setTimeout(() => {
      setConfirmDialog(dialog => dialog?.accessId === accessId ? null : dialog);
    }, 90000);
    return () => window.clearTimeout(timeout);
  }, [accessId]);

  const requestWebAccess = useEffectEvent(async (id: string, code: string, address: string) => {
    if (confirmDialog) {
      await invoke("decide_web_access", { id, approved: false });
      return;
    }
    setConfirmDialog({
      accessId: id,
      title: "Allow web controls?",
      message: `Device ${address} requests control of playback. Approve only if the browser shows code ${code}. Access lasts up to 12 hours.`,
      confirmLabel: "APPROVE",
      action: () => invoke<void>("decide_web_access", { id, approved: true }),
    });
  });
  function dismissConfirmation(confirmed = false) {
    if (!confirmDialog) return;
    const pending = confirmDialog;
    finishSurfaceClose(confirmOverlayRef.current, () => {
      setConfirmDialog(current => current === pending ? null : current);
      confirmOverlayRef.current?.removeAttribute("data-motion-closing");
      if (confirmed) void pending.action().catch(error => setMessage(`Action failed: ${String(error)}`));
      else if (pending.accessId) {
        void invoke("decide_web_access", { id: pending.accessId, approved: false })
          .catch(error => setMessage(String(error)));
      }
    });
  }
  const [playbackProfileReady, setPlaybackProfileReady] = useState(false);
  const [smoothStopEnabled, setSmoothStopEnabled] = useState(() => localStorage.getItem(smoothStopEnabledKey) !== "false");
  const [smoothStopDuration, setSmoothStopDuration] = useState(readSmoothStopDuration);
  const playbackFadeMs = smoothStopEnabled ? smoothStopDuration : 0;
  const [stopping, setStopping] = useState(false);
  const stoppingRef = useRef(false);
  const [seekPreview, setSeekPreview] = useState<number | null>(null);
  const seekRequestRef = useRef<{ target: number; songTitle: string; acceptUntil: number } | null>(null);
  const seekQueueRef = useRef(Promise.resolve());
  const wasPlayingRef = useRef(false);
  const advancingRef = useRef(false);
  const [advancing, setAdvancing] = useState(false);
  const dockWasPlayingRef = useRef(false);
  const autoAdvanceHandledRef = useRef("");
  const songLibraryRef = useRef<HTMLDivElement>(null);
  const songLibraryContentVisible = useExitPresence(songLibraryOpen, 300);
  useEffect(() => {
    if (showSmallLibrary) return;
    let active = true;
    let unlisten: (() => void) | undefined;
    let request = 0;
    const refresh = async () => {
      if (!active) return;
      const current = ++request;
      try {
        const recent = await invoke<SongEntry[]>("list_recent_songs");
        if (!active || current !== request) return;
        setRecentLibrarySongs(recent);
        setRecentLibraryError(false);
      } catch {
        if (active && current === request) setRecentLibraryError(true);
      }
    };
    void listen("recent-songs-changed", refresh).then(stop => {
      if (!active) {
        stop();
        return;
      }
      unlisten = stop;
      void refresh();
    }, () => { void refresh(); });
    return () => { active = false; unlisten?.(); };
  }, [libraryIndex, showSmallLibrary]);
  const [tempo, setTempo] = useState(120);
  const [tempoDraft, setTempoDraft] = useState("120");
  const [tempoOverrideActive, setTempoOverrideActive] = useState(false);
  const [transpose, setTranspose] = useState(0);
  const transposeRef = useRef(0);
  const [keyTimeline, setKeyTimeline] = useState<DetectedMidiKey[]>([]);
  const keyCueIndex = keyTimeline.findIndex(cue => cue.tick > lyrics.currentTick);
  const detectedKey = keyTimeline[keyCueIndex === -1 ? keyTimeline.length - 1 : keyCueIndex - 1];
  const [masterVolume, setMasterVolume] = useState(200);
  const [masterVolumeReady, setMasterVolumeReady] = useState(false);
  const [outputGainDb, setOutputGainDb] = useState(0);
  const [outputGainReady, setOutputGainReady] = useState(false);
  const savedOutputGainRef = useRef<number | null>(null);
  const [channelSoundfonts, setChannelSoundfonts] = useState<(string | null)[]>(Array(16).fill(null));
  const [channelSoundfontStatus, setChannelSoundfontStatus] = useState<string[]>(Array(16).fill("NOT CHECKED"));
  const [percussionModes, setPercussionModes] = useState<(boolean | null)[]>(Array(16).fill(null));
  const [instrumentOverrides, setInstrumentOverrides] = useState<{ enabled: boolean; program: number }[]>(Array.from({ length: 16 }, () => ({ enabled: false, program: 0 })));
  const [availableSoundFontPrograms, setAvailableSoundFontPrograms] = useState<{ program: number; name: string }[]>([]);
  const [detectedPercussionChannels, setDetectedPercussionChannels] = useState<boolean[]>(Array(16).fill(false));
  const [detectedBassChannels, setDetectedBassChannels] = useState<boolean[]>(Array(16).fill(false));
  const [detectedVoiceMelodyChannel, setDetectedVoiceMelodyChannel] = useState<number | null>(null);
  const voiceMelodyChannel = info.midi_loaded ? (detectedVoiceMelodyChannel ?? 0) : 0;
  const PRIORITY_DEFAULT = "__PIXEL_SYNTH_PRIORITY_DEFAULT__";

  useEffect(() => {
    localStorage.setItem("pixel-synth-beat-advance-ms", String(beatAdvanceMs));
  }, [beatAdvanceMs]);

  useEffect(() => {
    document.documentElement.dataset.theme = theme;
    document.documentElement.dataset.colorScheme = isLightTheme ? "light" : "dark";
    localStorage.setItem("pixel-synth-theme", theme);
  }, [theme, isLightTheme]);

  useEffect(() => {
    const scale = String(displayDpi / 96);
    document.documentElement.style.zoom = scale;
    document.documentElement.style.setProperty("--app-display-scale", scale);
    document.documentElement.style.setProperty("--app-font-family", appFonts[appFont]);
    localStorage.setItem("pixel-synth-display-dpi", String(displayDpi));
    localStorage.setItem("pixel-synth-app-font", appFont);
  }, [displayDpi, appFont]);

  useEffect(() => {
    const android = window.GNSynthAndroid;
    if (!floatingLyricsAvailable || !android?.setFloatingLyricsAppearance) return;
    const themeStyle = getComputedStyle(document.documentElement);
    const color = (property: string) => {
      const value = themeStyle.getPropertyValue(property).trim();
      return value.replace(/^#([\da-f])([\da-f])([\da-f])$/i, "#$1$1$2$2$3$3");
    };
    android.setFloatingLyricsAppearance(appFont, color("--surface"), color("--text"), color("--muted"), color("--accent"));
  }, [appFont, floatingLyricsAvailable, isLightTheme, theme]);

  useEffect(() => {
    if (serverUrl) void invoke("set_lan_font", { font: appFont }).catch(error => setMessage(String(error)));
  }, [appFont, serverUrl]);

  useEffect(() => {
    if (window.GNSynthAndroid) return;
    let active = true;
    const syncFullscreenState = () => {
      void getCurrentWindow().isFullscreen().then(value => { if (active) setIsFullscreen(value); }).catch(() => undefined);
    };
    const fullscreen = localStorage.getItem(fullscreenPreferenceKey) !== "false";
    void getCurrentWindow().setFullscreen(fullscreen).then(syncFullscreenState, syncFullscreenState);
    window.addEventListener("resize", syncFullscreenState);
    window.addEventListener("focus", syncFullscreenState);
    return () => {
      active = false;
      window.removeEventListener("resize", syncFullscreenState);
      window.removeEventListener("focus", syncFullscreenState);
    };
  }, []);

  async function toggleFullscreen() {
    try {
      if (window.GNSynthAndroid) {
        const next = !androidStatusBarHidden;
        window.GNSynthAndroid.setStatusBarHidden(next);
        setAndroidStatusBarHidden(next);
        return;
      }
      const next = !await getCurrentWindow().isFullscreen();
      await getCurrentWindow().setFullscreen(next);
      localStorage.setItem(fullscreenPreferenceKey, String(next));
      setIsFullscreen(next);
    } catch (error) {
      setMessage(`Fullscreen could not be changed: ${String(error)}`);
    }
  }

  function saveAudioRouting(next: AudioRouting) {
    audioDeviceDesiredRef.current = next;
    setMainDeviceId(next.main);
    setMonitorDeviceId(next.monitor);
    localStorage.setItem("pixel-synth-main-output", next.main);
    localStorage.setItem("pixel-synth-monitor-output", next.monitor);
  }

  function queueAudioDeviceChange(next: AudioRouting, mode = audioOutputMode, notice = "") {
    if (mode === "advanced") saveAudioRouting(next);
    const sequence = ++audioDeviceApplySequenceRef.current;
    setAudioDeviceApplying(true);
    setAudioDeviceError("");

    const apply = async () => {
      try {
        const result = await invoke<string>("set_audio_output_devices", {
          automaticOutput: mode === "automatic",
          mainDeviceId: next.main || null,
          monitorDeviceId: next.monitor || null,
        });
        audioDeviceAppliedRef.current = next;
        if (sequence === audioDeviceApplySequenceRef.current) {
          setAudioOutputMode(mode);
          localStorage.setItem("pixel-synth-audio-output-mode", mode);
          setAudioDeviceError("");
          setMessage(notice || result);
        }
      } catch (error) {
        if (sequence === audioDeviceApplySequenceRef.current) {
          const previous = audioDeviceAppliedRef.current;
          if (mode === "advanced") saveAudioRouting(previous);
          setAudioDeviceError(String(error));
          setMessage(`Audio device switch failed. ${String(error)}`);
        }
      }
    };

    audioDeviceApplyQueueRef.current = audioDeviceApplyQueueRef.current
      .catch(() => undefined)
      .then(apply)
      .finally(() => {
        if (sequence === audioDeviceApplySequenceRef.current) setAudioDeviceApplying(false);
      });
  }

  async function chooseAudioOutputMode(mode: AudioOutputMode) {
    if (mode === audioOutputMode) return;
    let routing = audioDeviceDesiredRef.current;
    let notice = "";
    if (mode === "advanced") {
      setAudioDeviceApplying(true);
      const { mainDeviceId, monitorDeviceId, devices } = await refreshAudioDevices(true);
      routing = { main: mainDeviceId, monitor: monitorDeviceId };
      if (devices) {
        const available = (id: string) => !id || devices.some(device => device.id === id);
        if (!available(routing.main)) {
          routing.main = devices.find(device => device.isDefault)?.id ?? devices[0]?.id ?? "";
          notice = "The saved Main output is unavailable. Advanced is using the default available output.";
        }
        if (!available(routing.monitor)) {
          routing.monitor = "";
          notice += `${notice ? " " : ""}The saved Monitor output is unavailable. Select a connected Monitor output in Preferences.`;
        }
      }
    }
    if (audioEngineReadyRef.current) {
      queueAudioDeviceChange(routing, mode, notice);
    } else {
      if (mode === "advanced") saveAudioRouting(routing);
      setAudioOutputMode(mode);
      localStorage.setItem("pixel-synth-audio-output-mode", mode);
      setAudioDeviceApplying(false);
      if (notice) setMessage(notice);
    }
  }

  async function refreshMidiOutputDevices() {
    setMidiOutputLoading(true);
    try {
      const devices = await invoke<MidiOutputDevice[]>("list_midi_output_devices");
      setMidiOutputDevices(devices);
      setMessage(`${devices.length} MIDI output port(s) available in the mixer.`);
    } catch (error) {
      setMessage(`MIDI output discovery failed: ${String(error)}`);
    } finally {
      setMidiOutputLoading(false);
    }
  }

  async function updateVirtualMidi(enabled: boolean) {
    setVirtualMidiBusy(true);
    setVirtualMidiMessage("");
    try {
      await invoke("set_virtual_midi_enabled", { enabled });
      setVirtualMidiEnabled(enabled);
      setMidiOutputDevices(await invoke<MidiOutputDevice[]>("list_midi_output_devices"));
    } catch (error) {
      setVirtualMidiMessage(String(error));
    } finally {
      setVirtualMidiBusy(false);
    }
  }

  async function testVirtualMidi() {
    setVirtualMidiBusy(true);
    setVirtualMidiMessage("");
    try {
      setVirtualMidiMessage(await invoke<string>("send_virtual_midi_test"));
    } catch (error) {
      setVirtualMidiMessage(String(error));
    } finally {
      setVirtualMidiBusy(false);
    }
  }

  async function changeMidiTimingTrim(trimMs: number) {
    setMidiTimingTrimMs(trimMs);
    try { await invoke("set_midi_output_timing_trim", { trimMs }); }
    catch (error) { setMessage(`MIDI timing could not be saved: ${String(error)}`); }
  }

  async function refreshAudioDevices(preview = false): Promise<{ mainDeviceId: string; monitorDeviceId: string; devices: AudioOutputDevice[] | null }> {
    try {
      const devices = await invoke<AudioOutputDevice[]>("list_audio_output_devices");
      setAudioDevices(devices);
      setAudioDeviceError("");
      const defaultDevice = devices.find(device => device.isDefault) ?? devices[0];
      const savedMain = localStorage.getItem("pixel-synth-main-output");
      const savedMonitor = localStorage.getItem("pixel-synth-monitor-output") ?? "";
      // No stored key means first launch: choose the system default. An explicitly
      // stored empty string means the user intentionally disabled Main output.
      const migrateOutputId = (id: string) => devices.find(device => device.legacyId === id)?.id ?? id;
      const nextMain = savedMain === null ? (defaultDevice?.id ?? "") : migrateOutputId(savedMain);
      const nextMonitor = migrateOutputId(savedMonitor);
      const previous = audioDeviceDesiredRef.current;
      const next = { main: nextMain, monitor: nextMonitor };
      if (!preview) {
        if (audioEngineReadyRef.current && (previous.main !== next.main || previous.monitor !== next.monitor)) {
          queueAudioDeviceChange(next);
        } else if (savedMain !== null || defaultDevice) {
          saveAudioRouting(next);
        }
      }
      return { mainDeviceId: nextMain, monitorDeviceId: nextMonitor, devices };
    } catch (error) {
      setAudioDeviceError(String(error));
      return {
        mainDeviceId: localStorage.getItem("pixel-synth-main-output") ?? "",
        monitorDeviceId: localStorage.getItem("pixel-synth-monitor-output") ?? "",
        devices: null,
      };
    }
  }

  async function refreshAudioDevicesFromPreferences() {
    const dialog = audioRefreshDialogRef.current;
    if (!dialog || dialog.open) return;
    dialog.showModal();
    try {
      // Give the WebView a paint before native device discovery starts.
      await new Promise<void>(resolve => {
        window.requestAnimationFrame(() => window.requestAnimationFrame(() => resolve()));
      });
      await refreshAudioDevices();
    } finally {
      dialog.close();
    }
  }

  function chooseMainDevice(id: string) {
    const next = { ...audioDeviceDesiredRef.current, main: id };
    if (audioEngineReadyRef.current) queueAudioDeviceChange(next);
    else {
      audioDeviceDesiredRef.current = next;
      setMainDeviceId(id);
      localStorage.setItem("pixel-synth-main-output", id);
    }
  }
  function chooseMonitorDevice(id: string) {
    const next = { ...audioDeviceDesiredRef.current, monitor: id };
    if (audioEngineReadyRef.current) queueAudioDeviceChange(next);
    else {
      audioDeviceDesiredRef.current = next;
      setMonitorDeviceId(id);
      localStorage.setItem("pixel-synth-monitor-output", id);
    }
  }

  async function refreshStatus() {
    const next = await invoke<EngineInfo>("engine_status");
    setInfo(next);
  }

  async function startAudioEngine() {
    if (busy || info.initialized) return;
    setBusy(true);
    setEngineError("");
    try {
      const desiredRouting = { ...audioDeviceDesiredRef.current };
      const result = await invoke<string>("engine_initialize", {
        automaticOutput: !advancedAudio,
        mainDeviceId: desiredRouting.main || null,
        monitorDeviceId: desiredRouting.monitor || null,
      });
      audioEngineReadyRef.current = true;
      const latestRouting = audioDeviceDesiredRef.current;
      let startupMessage = result;
      let appliedRouting = desiredRouting;
      if (latestRouting.main !== desiredRouting.main || latestRouting.monitor !== desiredRouting.monitor) {
        try {
          startupMessage = await invoke<string>("set_audio_output_devices", {
            automaticOutput: !advancedAudio,
            mainDeviceId: latestRouting.main || null,
            monitorDeviceId: latestRouting.monitor || null,
          });
          appliedRouting = { ...latestRouting };
        } catch (deviceError) {
          setAudioDeviceError(String(deviceError));
          audioDeviceDesiredRef.current = desiredRouting;
          setMainDeviceId(desiredRouting.main);
          setMonitorDeviceId(desiredRouting.monitor);
          localStorage.setItem("pixel-synth-main-output", desiredRouting.main);
          localStorage.setItem("pixel-synth-monitor-output", desiredRouting.monitor);
          startupMessage = `Audio engine started, but the device selection made during startup could not be applied: ${String(deviceError)}`;
        }
      }
      audioDeviceAppliedRef.current = { ...appliedRouting };
      setMessage(startupMessage);
      await refreshStatus();
      await refreshSoundfonts();
    } catch (error) {
      const detail = String(error);
      const friendly = `Audio engine could not start: ${detail}. Check the FluidSynth DLLs, Windows output device, and audio format.`;
      setEngineError(friendly);
      setMessage(friendly);
      try { await refreshStatus(); } catch { /* Keep the original startup error visible. */ }
    } finally {
      setBusy(false);
    }
  }

  async function rebuildAudioEngine(routing: AudioRouting) {
    audioEngineReadyRef.current = false;
    const result = await invoke<string>("reset_audio_engine", {
      fadeMs: playbackFadeMs,
      automaticOutput: !advancedAudio,
      mainDeviceId: routing.main || null,
      monitorDeviceId: routing.monitor || null,
    });
    audioEngineReadyRef.current = true;
    audioDeviceAppliedRef.current = routing;
    await Promise.all([
      invoke("set_output_bus_volumes", { mainPercent: advancedAudio ? mainOutputPercent : 100, monitorPercent: monitorOutputPercent }),
      invoke("set_monitor_mode_enabled", { enabled: monitorModeEnabled }),
    ]);
    const restoredSoundfonts = await invoke<SoundFontEntry[]>("list_soundfonts");
    setSoundfonts(restoredSoundfonts);
    await refreshStatus();
    return { result, restoredSoundfonts };
  }

  async function resetAudioEngine() {
    if (busy) return;
    const reloadSong = info.midi_loaded && Boolean(songKey) ? songKey : "";
    setBusy(true);
    setEngineError("");
    setPlaybackStopped(true);
    try {
      const { result, restoredSoundfonts } = await rebuildAudioEngine(audioDeviceDesiredRef.current);
      setMessage(result);
      if (reloadSong) {
        if (await loadLibrarySong(reloadSong, true, restoredSoundfonts)) {
          setMessage("Audio engine reset. SoundFonts and the current MIDI song were restored.");
        }
      }
    } catch (error) {
      const detail = `Audio engine reset failed: ${String(error)}`;
      setEngineError(detail);
      setMessage(detail);
      try { await refreshStatus(); } catch { /* Keep the reset error visible. */ }
    } finally {
      setBusy(false);
    }
  }

  const recoverAudioEngine = useEffectEvent(async () => {
    if (busy || audioDeviceApplying || document.hidden || audioRecoveryAttemptedRef.current || audioRecoveryRunningRef.current) return;
    audioRecoveryAttemptedRef.current = true;
    audioRecoveryRunningRef.current = true;
    setBusy(true);
    setAudioDeviceApplying(true);
    showToast("Audio stopped working. Resetting the engine.");
    try {
      setPlaybackStopped(true);
      const { restoredSoundfonts } = await rebuildAudioEngine(audioDeviceDesiredRef.current);
      if (!await confirmAudioRendering()) throw new Error("The reset engine could not render audio.");
      if (songKey) await loadLibrarySong(songKey, true, restoredSoundfonts);
      setEngineError("");
      setAudioDeviceError("");
      showToast("Audio engine restored.");
    } catch (error) {
      const detail = `Audio recovery failed: ${String(error)}`;
      setEngineError(detail);
      showToast(detail);
      try { await refreshStatus(); } catch { /* Keep the recovery error visible. */ }
    } finally {
      audioRecoveryRunningRef.current = false;
      setAudioDeviceApplying(false);
      setBusy(false);
    }
  });

  useEffect(() => {
    if (startupLoading || busy || audioDeviceApplying) return;
    let active = true;
    let previous: AudioRenderProgress | undefined;
    let timer: number;
    const clearSample = () => { previous = undefined; };
    async function checkAudio() {
      try {
        if (document.hidden) {
          clearSample();
          return;
        }
        const progress = await invoke<AudioRenderProgress>("audio_render_progress");
        if (!active || document.hidden) return;
        if (previous !== undefined) {
          if (audioIsRendering(previous, progress)) {
            audioRecoveryAttemptedRef.current = false;
          } else {
            await recoverAudioEngine();
          }
        }
        previous = progress;
      } catch {
        clearSample();
      } finally {
        if (active) timer = window.setTimeout(() => void checkAudio(), 2000);
      }
    }
    document.addEventListener("visibilitychange", clearSample);
    void checkAudio();
    return () => {
      active = false;
      window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", clearSample);
    };
  }, [startupLoading, busy, audioDeviceApplying]);

  async function run(action: () => Promise<string>) {
    setBusy(true);
    try {
      const result = await action();
      setMessage(result);
      await refreshStatus();
    } catch (error) {
      setMessage(String(error));
    } finally {
      setBusy(false);
    }
  }

  function askForConfirmation(title: string, message: string, action: () => Promise<void>, confirmLabel = "CONFIRM") {
    setConfirmDialog({ title, message, action, confirmLabel });
  }

  async function loadSongWithPlaybackGuard(songPath: string) {
    // A load action always returns to the player, whether it loads immediately
    // or first asks for confirmation because another song is playing.
    setSongLibraryOpen(false);
    setSelectedLibrarySong(null);
    setSelectedPlaylistSong(null);
    setMobileDrawer(null);
    const load = async () => { await loadLibrarySong(songPath); };
    if (lyrics.playing) {
      askForConfirmation("Replace current playback?", "A song is currently playing. Stop it and load the selected song?", load, "STOP & LOAD");
      return;
    }
    await load();
  }

  function songTitleForPath(path: string) {
    return songsByPath.get(path)?.title || path.split(/[\\/]/).pop() || path;
  }

  function enqueueSong(songPath: string) {
    setSongQueue(current => [...current, songPath]);
    flashCollectionButton(queueNavRef.current);
    showToast(`${songTitleForPath(songPath)} added to Queue`);
  }
  const enqueueSongRef = useRef(enqueueSong);
  enqueueSongRef.current = enqueueSong;

  function addSongToQueue(songPath: string) {
    enqueueSong(songPath);
    setSelectedLibrarySong(null);
  }

  function moveQueueSong(from: number, to: number) {
    if (from === to || from < 0 || to < 0) return;
    setSongQueue(current => {
      if (from >= current.length || to >= current.length) return current;
      const next = [...current];
      const [item] = next.splice(from, 1);
      next.splice(to, 0, item);
      return next;
    });
    queueDragIndexRef.current = to;
    setDraggingQueueIndex(to);
  }

  function beginQueueDrag(index: number, event: ReactPointerEvent<HTMLButtonElement>) {
    event.preventDefault();
    queueDragIndexRef.current = index;
    setDraggingQueueIndex(index);
    queueListRef.current?.setPointerCapture(event.pointerId);
  }

  function moveQueueDragAt(clientY: number) {
    const from = queueDragIndexRef.current;
    if (from === null || !queueListRef.current) return;
    const rows = Array.from(queueListRef.current.querySelectorAll<HTMLElement>(".queue-track"));
    const target = rows.findIndex(row => clientY < row.getBoundingClientRect().top + row.getBoundingClientRect().height / 2);
    const to = target < 0 ? rows.length - 1 : target;
    if (to !== from) moveQueueSong(from, to);
  }

  function finishQueueDrag() {
    queueDragIndexRef.current = null;
    setDraggingQueueIndex(null);
  }

  const playlistIndex = playlistSongs.indexOf(songKey);
  const nextPlaylistSong = playlistIndex >= 0 ? playlistSongs[playlistIndex + 1] : undefined;
  const nextSong = songQueue[0] ?? nextPlaylistSong;
  const nextIndex = nextSong ? playlistSongs.indexOf(nextSong) : -1;
  const laterSong = songQueue[1] ?? (nextIndex >= 0 ? playlistSongs[nextIndex + 1] : undefined);
  const playlistCount = !songQueue.length && playlistIndex >= 0 ? playlistSongs.length : null;
  const nextTitle = nextSong ? songTitleForPath(nextSong) : "";
  const laterTitle = laterSong ? songTitleForPath(laterSong) : "";

  useEffect(() => {
    if (serverUrl) {
      void invoke("set_lan_upcoming", { titles: [nextTitle, laterTitle], playlistCount, queue: songQueue.map(songTitleForPath) })
        .catch(error => setMessage(String(error)));
    }
  }, [serverUrl, nextTitle, laterTitle, playlistCount, songQueue, songsByPath]);


  async function advanceSong(startPlaylistSong: boolean) {
    if (!nextSong || busy || advancingRef.current) return;
    const queued = songQueue.length > 0;
    advancingRef.current = true;
    setAdvancing(true);
    wasPlayingRef.current = false;
    try {
      if (!await loadLibrarySong(nextSong)) return;
      if (queued || startPlaylistSong) {
        await invoke<string>("play_midi");
        if (queued) setSongQueue(current => {
          const index = current.indexOf(nextSong);
          return index < 0 ? current : [...current.slice(0, index), ...current.slice(index + 1)];
        });
        setPlaybackStopped(false);
        await refreshStatus();
        setMessage(queued ? "Playing next queued song." : "Playing next playlist song.");
      }
    } catch (error) {
      setMessage(`Could not advance playback: ${String(error)}`);
    } finally {
      advancingRef.current = false;
      setAdvancing(false);
    }
  }

  async function playSongFromCollection(songPath: string) {
    // Playing from either collection surface should immediately return to player.
    setSongLibraryOpen(false);
    setSelectedLibrarySong(null);
    setSelectedPlaylistSong(null);
    setMobileDrawer(null);
    const start = async () => {
      if (lyrics.playing || songKey !== songPath || !info.midi_loaded) {
        if (!await loadLibrarySong(songPath)) return;
      }
      else await invoke("apply_mixer", { channels });
      await invoke<string>("play_midi");
      setPlaybackStopped(false);
      await refreshStatus();
      setMessage("Playback started.");
    };
    if (lyrics.playing) {
      askForConfirmation("Replace current playback?", "A song is currently playing. Stop it and load this song before starting playback?", start, "STOP & PLAY");
      return;
    }
    try { await start(); } catch (error) { setMessage(`Could not start song: ${String(error)}`); }
  }

  function librarySongButtons(song: SongEntry, fromHistory = false) {
    function runAction(action: (path: string) => void | Promise<void>) {
      if (fromHistory) {
        closeMotionDialog(playedSongsDialogRef.current, () => {
          setPlayedSongsOpen(false);
          void action(song.path);
        });
        return;
      }
      void action(song.path);
    }
    return <>
      <button data-icon-only type="button" className="btn btn-small song-play-btn" disabled={busy} aria-label={`Play ${song.title}`} onClick={() => runAction(playSongFromCollection)}><Icon name="play" /></button>
      <button data-icon-only type="button" className="btn btn-small song-load-btn icon-action" disabled={busy} aria-label={`Load ${song.title}`} onClick={() => runAction(loadSongWithPlaybackGuard)}><Icon name="arrow-down" /></button>
      <button data-icon-only className="btn btn-small song-queue-btn icon-action" aria-label={`Queue ${song.title}`} onClick={() => addSongToQueue(song.path)}><Icon name="list-plus" /></button>
      <button className="btn btn-small song-add-btn" aria-label={`Add ${song.title} to playlist`} onClick={() => runAction(addToPlaylist)}><Icon name="list-plus" /> LIST</button>
    </>;
  }

  function renderLibrarySong(song: SongEntry, reason?: string) {
    const rowKey = `${reason ? "suggested" : "library"}:${song.path}`;
    const selected = selectedLibrarySong === rowKey;
    const loaded = songKey === song.path && info.midi_loaded;
    const toggle = () => setSelectedLibrarySong(current => current === rowKey ? null : rowKey);
    return <div key={rowKey}
      className={`library-song${selected ? " library-song-selected" : ""}`}
      onClick={toggle}>
      <span className="song-title">
        {song.title}{reason && <small className="library-suggestion-reason">{reason}</small>}
        {loaded && <span className="song-library-status-dot" data-playing={lyrics.playing}
          role="img" aria-label={lyrics.playing ? "Playing" : "Loaded"} title={lyrics.playing ? "Playing" : "Loaded"} />}
      </span>
      <SongActionsExpand open={selected}>{() => <div className="library-song-actions" onClick={event => event.stopPropagation()}>
        {librarySongButtons(song)}
      </div>}</SongActionsExpand>
    </div>;
  }

  const stopPlayback = useEffectEvent(async () => {
    await stopPlaybackNow();
  });

  async function stopPlaybackNow() {
    if (stoppingRef.current) return;
    stoppingRef.current = true;
    setStopping(true);
    autoAdvanceHandledRef.current = songKey;
    try {
      const result = await invoke<string>("stop_midi", { fadeMs: playbackFadeMs });
      if (result === "Playback stopped.") setPlaybackStopped(true);
      setMessage(result);
    } catch (error) {
      setMessage(String(error));
    } finally {
      stoppingRef.current = false;
      setStopping(false);
    }
  }

  async function togglePlayback() {
    if (busy || !info.midi_loaded) return;
    if (lyrics.playing) {
      await stopPlaybackNow();
      return;
    }
    await run(async () => {
      await invoke("apply_mixer", { channels });
      const result = await invoke<string>("play_midi");
      setPlaybackStopped(false);
      return result;
    });
  }

  async function runFileOperation(task: () => Promise<void>, reportError: (error: unknown) => void) {
    if (busy || fileOperationPendingRef.current) return;
    fileOperationPendingRef.current = true;
    setBusy(true);
    try {
      await task();
    } catch (error) {
      reportError(error);
    } finally {
      setFileOperationTitle("");
      fileOperationPendingRef.current = false;
      setBusy(false);
    }
  }

  async function showFileOperationProgress(title: string) {
    setFileOperationTitle(title);
    await new Promise<void>(resolve => {
      window.requestAnimationFrame(() => window.requestAnimationFrame(() => resolve()));
    });
  }

  async function pickSoundFont() {
    await runFileOperation(async () => {
      const selected = window.GNSynthAndroid
        ? await requestAndroidPicker("pickSoundFont", () => setFileOperationTitle("Importing SoundFont..."))
        : await open({ multiple: false, directory: false, filters: [{ name: "SoundFont files", extensions: ["sf2", "sf3"] }] });
      if (typeof selected !== "string" || !selected) return;
      await showFileOperationProgress("Loading SoundFont...");
      const result = await invoke<string>("load_soundfont", { path: selected });
      setSoundfont(selected);
      await Promise.all([refreshStatus(), refreshSoundfonts()]);
      setMessage(result);
    }, error => setMessage(`Could not load SoundFont: ${String(error)}`));
  }

  async function pickLibrarySource(isZip: boolean) {
    await runFileOperation(async () => {
      const selected = window.GNSynthAndroid
        ? await requestAndroidPicker(isZip ? "pickMidiZip" : "pickMidiFolder", () =>
            setFileOperationTitle(isZip ? "Importing MIDI ZIP..." : "Importing MIDI folder..."))
        : await open(isZip
          ? { multiple: false, directory: false, filters: [{ name: "MIDI ZIP archive", extensions: ["zip"] }] }
          : { multiple: false, directory: true });
      if (typeof selected !== "string" || !selected) return;
      setLibraryFolder(selected);
      setMessage(isZip ? "MIDI ZIP selected. Scan Library to index its songs."
        : "MIDI folder selected. Scan Library to index its songs.");
    }, error => setMessage(`Could not import MIDI library: ${String(error)}`));
  }

  async function refreshSharedMidiFolder(importFiles = false) {
    await runFileOperation(async () => {
      setSharedMidiBusy(true);
      setSharedMidiStatus("");
      try {
        const directory = await requestAndroidPicker(importFiles ? "pickSharedMidiFiles" : "requestMidiStorage",
          () => setFileOperationTitle("Importing MIDI files..."));
        if (importFiles && !directory) return;
        await showFileOperationProgress("Scanning shared MIDI folder...");
        setSharedMidiFolder(directory);
        await invoke("scan_shared_midi_library", { directory });
        const library = await invoke<IndexedLibrary>("get_indexed_library");
        setLibraryIndex(library);
        setSharedMidiStatus(directory ? (importFiles ? "MIDI files added." : "Shared folder scanned.") : "Storage access is off.");
      } finally {
        setSharedMidiBusy(false);
      }
    }, error => setSharedMidiStatus(`Could not scan the shared folder: ${String(error)}`));
  }

  async function openPreferencesQr(title: string, url: string) {
    setPreferencesQrPending(true);
    try {
      const svg = await invoke<string>("generate_lan_qr", { url });
      setPreferencesQr({ title, url, svg });
    } catch (error) {
      setMessage(`Could not generate QR code: ${String(error)}`);
    } finally {
      setPreferencesQrPending(false);
    }
  }

  async function refreshSoundfonts() {
    const items = await invoke<SoundFontEntry[]>("list_soundfonts");
    setSoundfonts(items);
  }

  async function resetAllSongSoundfontAssignments() {
    const confirmed = window.confirm(
      "Clear explicit SoundFont overrides for ALL songs?\n\nEvery channel will inherit the current highest-priority SoundFont. This default will follow future priority changes. Your SoundFont library, song library, playlists, mixer settings, lyrics, tempo, transpose, and master volume will be preserved.\n\nStop playback before continuing."
    );
    if (!confirmed) return;
    setBusy(true);
    try {
      const result = await invoke<string>("reset_all_song_soundfont_profiles");
      setChannelSoundfonts(Array(16).fill(null));
      setProfileState("All songs · inheriting SoundFont priority default");
      setMessage(result);
      await refreshStatus();
    } catch (error) {
      setMessage(`Could not reset SoundFont assignments: ${String(error)}`);
    } finally {
      setBusy(false);
    }
  }

  async function moveSoundfont(index: number, direction: -1 | 1) {
    const target = index + direction;
    if (target < 0 || target >= soundfonts.length) return;
    const reordered = [...soundfonts];
    [reordered[index], reordered[target]] = [reordered[target], reordered[index]];
    try {
      const updated = await invoke<SoundFontEntry[]>("set_soundfont_priority", { orderedPaths: reordered.map(item => item.path) });
      setSoundfonts(updated);
      setMessage("SoundFont priority updated.");
    } catch (error) { setMessage(String(error)); }
  }

  async function toggleSoundfont(sf: SoundFontEntry) {
    const enabled = sf.id === null;
    const filename = sf.path.split(/[\\/]/).pop() || sf.path;
    setBusy(true);
    try {
      const updated = await invoke<SoundFontEntry[]>("set_soundfont_enabled", { path: sf.path, enabled });
      setSoundfonts(updated);
      if (info.midi_loaded) {
        const [, statuses] = await invoke<[string, string[]]>("apply_song_soundfont_profile", { channelSoundfonts });
        setChannelSoundfontStatus(statuses);
      }
      await refreshStatus();
      setMessage(`${filename} ${enabled ? "enabled" : "disabled"}.`);
    } catch (error) {
      setMessage(`SoundFont change failed: ${String(error)}`);
    } finally {
      setBusy(false);
    }
  }

  async function choosePercussionSoundfont(path: string | null) {
    setBusy(true);
    try {
      const statuses = await invoke<[string, string] | null>("set_percussion_soundfont", { path });
      setPercussionSoundfontPath(path);
      if (statuses && info.midi_loaded) {
        setChannelSoundfontStatus(current => current.map((status, channel) =>
          (channel === 9 || channel === 10) && channelSoundfonts[channel] === null ? statuses[channel - 9] : status
        ));
      }
      setMessage(path ? "Percussion SoundFont updated." : "Percussion now follows library priority.");
    } catch (error) {
      setMessage(`Could not change the percussion SoundFont: ${String(error)}`);
    } finally {
      setBusy(false);
    }
  }

  async function deleteSoundfont(path: string) {
    const filename = path.split(/[\\/]/).pop() || path;
    askForConfirmation(`Delete “${filename}” from the SoundFont library?`, "This also removes its saved channel assignments from song profiles.", async () => {
    try {
      const updated = await invoke<SoundFontEntry[]>("delete_soundfont", { path });
      setSoundfonts(updated);
      let replacementMessage = "";
      if (songKey && info.midi_loaded && updated.length > 0) {
        const [resolved, resolvedStatuses] = await invoke<[(string | null)[], string[]]>("assign_missing_song_soundfonts", { songKey });
        setChannelSoundfonts(resolved);
        setChannelSoundfontStatus(resolvedStatuses);
        replacementMessage = " Missing channel assignments were reassigned and saved.";
      } else {
        setChannelSoundfonts(current => current.map(item => item === path ? null : item));
      }
      await refreshStatus();
      setMessage(`Removed ${filename} from the SoundFont library. The original file remains on disk.${replacementMessage}`);
    } catch (error) { setMessage(String(error)); }
    }, "DELETE SOUNDFONT");
  }

  async function indexLibrarySource(source: string, isZip: boolean) {
    await showFileOperationProgress(isZip ? "Indexing MIDI ZIP..." : "Scanning MIDI folder...");
    const items = isZip
      ? await invoke<SongEntry[]>("scan_midi_zip", { archivePath: source })
      : await invoke<SongEntry[]>("scan_midi_library", { directory: source });
    const library = await invoke<IndexedLibrary>("get_indexed_library");
    setLibraryIndex(library);
    if (items.length === 0) {
      setMessage(isZip
        ? "ZIP opened, but no .mid or .midi files were found."
        : "No .mid or .midi files found in this folder.");
    } else {
      setMessage(`Successfully indexed ${items.length.toLocaleString()} MIDI songs${isZip ? " from ZIP archive" : ""}.`);
    }
  }

  async function scanLibrary() {
    const source = libraryFolder.trim();
    if (!source) return;
    await runFileOperation(() => indexLibrarySource(source, /\.zip(?:$|[?#])/i.test(source)),
      error => setMessage(`MIDI library scan failed: ${String(error)}`));
  }

  async function manageLibrarySong(song: SongEntry, action: LibrarySongAction) {
    await runFileOperation(async () => {
      setLibraryBrowseStatus("");
      const status = await invoke<string>("manage_library_song", { path: song.path, action });
      setLibraryIndex(await invoke<IndexedLibrary>("get_indexed_library"));
      setLibraryBrowseStatus(status);
    }, error => setLibraryBrowseStatus(`Could not update the library: ${String(error)}`));
  }

  async function refreshPlaylists() {
    try {
      let items = await invoke<PlaylistEntry[]>("list_playlists");
      if (items.length === 0 && !defaultPlaylistCreationRef.current) {
        defaultPlaylistCreationRef.current = true;
        try {
          await invoke<number>("create_playlist", { name: "Default" });
          items = await invoke<PlaylistEntry[]>("list_playlists");
        } finally {
          defaultPlaylistCreationRef.current = false;
        }
      }
      setPlaylists(items);
      setSelectedPlaylist(current => current === "" || !items.some(item => item.id === current) ? (items.length ? items[0].id : "") : current);
    } catch (error) { setMessage(String(error)); }
  }

  async function flushCurrentSongProfileState() {
    if (mixerSaveTimerRef.current !== null) { window.clearTimeout(mixerSaveTimerRef.current); mixerSaveTimerRef.current = null; }
    await mixerSaveQueueRef.current.catch(() => undefined);
    if (!songKey || !info.initialized || !info.midi_loaded) return;
    await queueMixerProfileSave(songKey, channels);
    if (playbackProfileReady) await queuePlaybackProfileSave(transposeRef.current);
    if (channelSoundfonts.some(path => path !== null)) await invoke("save_song_soundfont_profile", { songKey, channelSoundfonts });
    if (percussionModes.some(mode => mode !== null)) await invoke("save_song_percussion_modes", { songKey, channelModes: percussionModes });
  }

  async function refreshProfiles() {
    try { setProfiles(await invoke<ProfileEntry[]>("list_profiles")); }
    catch (error) { setMessage(`Profile list could not be loaded: ${String(error)}`); }
  }

  async function createProfile() {
    const name = window.prompt("Name this Pixel Synth profile:");
    if (name === null) return;
    if (lyrics.playing) { setMessage("Stop playback before creating a new profile."); return; }
    setBusy(true);
    try {
      await flushCurrentSongProfileState();
      const currentSong = songKey && info.midi_loaded ? songKey : "";
      setProfiles(await invoke<ProfileEntry[]>("create_profile", { name }));
      const nextSoundfonts = await invoke<SoundFontEntry[]>("list_soundfonts");
      setSoundfonts(nextSoundfonts);
      await refreshPlaylists();
      setMixerProfileReady(false);
      setPlaybackProfileReady(false);
      if (currentSong) {
        await loadLibrarySong(currentSong, true, nextSoundfonts);
      }
      setMessage(`Created profile '${name.trim()}' with soundfont.sf2 as its default SoundFont. Changes are saved automatically.`);
    } catch (error) {
      setMessage(`Profile creation failed: ${String(error)}`);
    } finally {
      setBusy(false);
    }
  }

  async function switchProfile(profile: ProfileEntry) {
    if (profile.active) return;
    if (lyrics.playing) { setMessage("Stop playback before switching profiles."); return; }
    if (!window.confirm(`Switch to '${profile.name}'? The current profile will be saved automatically. Playback will remain stopped.`)) return;
    setBusy(true);
    try {
      await flushCurrentSongProfileState();
      const currentSong = songKey && info.midi_loaded ? songKey : "";
      const result = await invoke<string>("switch_profile", { profileId: profile.id });
      setProfiles(await invoke<ProfileEntry[]>("list_profiles"));
      const nextSoundfonts = await invoke<SoundFontEntry[]>("list_soundfonts");
      setSoundfonts(nextSoundfonts);
      await refreshPlaylists();
      setMixerProfileReady(false);
      setPlaybackProfileReady(false);
      if (currentSong) {
        await loadLibrarySong(currentSong, true, nextSoundfonts);
        setProfileState(`Active profile: ${profile.name} · current song settings restored`);
      } else {
        setSongKey("");
        setChannels(defaultChannels());
        setChannelSoundfonts(Array(16).fill(null));
        setPercussionModes(Array(16).fill(null));
        setProfileState(`Active profile: ${profile.name} · load a song to restore its mixer`);
        setMessage(`${result} Load a song to apply its saved mixer and channel routing.`);
      }
    } catch (error) { setMessage(`Profile switch failed: ${String(error)}`); }
    finally { setBusy(false); }
  }

  async function renameProfile(profile: ProfileEntry) {
    const name = window.prompt("Rename profile:", profile.name);
    if (name === null) return;
    try { setProfiles(await invoke<ProfileEntry[]>("rename_profile", { profileId: profile.id, name })); setMessage("Profile renamed."); }
    catch (error) { setMessage(`Profile rename failed: ${String(error)}`); }
  }

  async function deleteProfile(profile: ProfileEntry) {
    askForConfirmation(`Delete profile “${profile.name}”?`, "This permanently deletes the profile and its saved profile data. This cannot be undone.", async () => {
      try { setProfiles(await invoke<ProfileEntry[]>("delete_profile", { profileId: profile.id })); setMessage(`Deleted profile '${profile.name}'.`); }
      catch (error) { setMessage(`Profile deletion failed: ${String(error)}`); }
    }, "DELETE PROFILE");
  }

  async function exportProfile(profile: ProfileEntry) {
    const path = await save({ defaultPath: `${profile.name.replace(/[^a-z0-9-_ ]/gi, "_")}.pxprofile`, filters: [{ name: "Pixel Synth Profile", extensions: ["pxprofile"] }] });
    if (!path) return;
    try { if (profile.active) await flushCurrentSongProfileState(); setMessage(await invoke<string>("export_profile_file", { profileId: profile.id, path })); }
    catch (error) { setMessage(`Profile export failed: ${String(error)}`); }
  }

  async function importProfile() {
    const path = await open({ multiple: false, directory: false, filters: [{ name: "Pixel Synth Profile", extensions: ["pxprofile"] }] });
    if (typeof path !== "string") return;
    try { setProfiles(await invoke<ProfileEntry[]>("import_profile_file", { path })); setMessage("Profile imported with its embedded SoundFont files. Select it from the profile list to activate it."); }
    catch (error) { setMessage(`Profile import failed: ${String(error)}`); }
  }

  async function backupPlaylists() {
    try {
      const path = await save({ defaultPath: "PixelSynth-Playlists.pspl", filters: [{ name: "Pixel Synth Playlist Backup", extensions: ["pspl"] }] });
      if (!path) return;
      setMessage(await invoke<string>("export_playlists_file", { path }));
    } catch (error) { setMessage(`Playlist backup failed: ${String(error)}`); }
  }

  async function deleteSelectedPlaylist() {
    if (selectedPlaylist === "") return;
    const current = playlists.find(item => item.id === selectedPlaylist);
    if (!current) return;
    askForConfirmation(`Delete playlist “${current.name}”?`, `This permanently deletes the playlist and its ${current.song_count} saved song entries. Your MIDI files will not be deleted.`, async () => {
      try {
        await invoke<string>("delete_playlist", { playlistId: current.id });
        const remaining = await invoke<PlaylistEntry[]>("list_playlists");
        setPlaylists(remaining);
        const nextId = remaining[0]?.id;
        setSelectedPlaylist(nextId ?? "");
        setPlaylistSongs(nextId == null ? [] : await invoke<string[]>("get_playlist_songs", { playlistId: nextId }));
        setMessage(`Playlist “${current.name}” deleted.`);
      } catch (error) { setMessage(`Playlist deletion failed: ${String(error)}`); }
    }, "DELETE PLAYLIST");
  }

  async function importPlaylists() {
    try {
      const path = await open({ multiple: false, directory: false, filters: [{ name: "Pixel Synth Playlist Backup", extensions: ["pspl"] }] });
      if (typeof path !== "string") return;
      setMessage(await invoke<string>("import_playlists_file", { path }));
      await refreshPlaylists();
      if (selectedPlaylist !== "") await refreshPlaylistSongs(selectedPlaylist);
    } catch (error) { setMessage(`Playlist import failed: ${String(error)}`); }
  }

  async function refreshPlaylistSongs(playlistId: number) {
    try { setPlaylistSongs(await invoke<string[]>("get_playlist_songs", { playlistId })); }
    catch (error) { setMessage(String(error)); setPlaylistSongs([]); }
  }

  async function createPlaylist() {
    const name = window.prompt("New playlist name:");
    if (!name?.trim()) return;
    try {
      const id = await invoke<number>("create_playlist", { name });
      setSelectedPlaylist(id);
      await refreshPlaylists();
      setMessage(`Playlist created: ${name}`);
    } catch (error) { setMessage(String(error)); }
  }

  async function renameSelectedPlaylist() {
    if (selectedPlaylist === "") return;
    const current = playlists.find(item => item.id === selectedPlaylist);
    const name = window.prompt("Rename playlist:", current?.name ?? "");
    if (!name?.trim() || name.trim() === current?.name) return;
    try {
      const result = await invoke<string>("rename_playlist", { playlistId: selectedPlaylist, name: name.trim() });
      await refreshPlaylists();
      setMessage(result);
    } catch (error) { setMessage(`Playlist rename failed: ${String(error)}`); }
  }

  async function addToPlaylist(songPath: string) {
    const playlistId = selectedPlaylist === "" ? playlists[0]?.id : selectedPlaylist;
    if (playlistId === undefined) { showToast("Create a playlist first."); return; }
    try {
      const title = songTitleForPath(songPath);
      const playlistName = playlists.find(playlist => playlist.id === playlistId)?.name ?? "Playlist";
      const added = await invoke<boolean>("add_song_to_playlist", { playlistId, songPath });
      flashCollectionButton(playlistNavRef.current);
      showToast(added ? `${title} added to ${playlistName}` : `${title} is already in ${playlistName}`);
      await refreshPlaylists();
      await refreshPlaylistSongs(playlistId);
    } catch (error) { setMessage(String(error)); }
  }

  async function importPlaylistMidi() {
    if (selectedPlaylist === "") return;
    const playlistId = selectedPlaylist;
    const android = window.GNSynthAndroid;
    await runFileOperation(async () => {
      let paths: string[];
      let skipped = 0;
      try {
        if (android) {
          const selection = await requestAndroidPicker("pickPlaylistMidiFiles", () =>
            setFileOperationTitle("Importing MIDI files..."));
          if (!selection) return;
          ({ paths, skipped } = JSON.parse(selection) as { paths: string[]; skipped: number });
        } else {
          const selection = await open({ multiple: true, directory: false, filters: [{ name: "MIDI files", extensions: ["mid", "midi"] }] });
          if (!selection?.length) return;
          paths = selection;
        }
        await showFileOperationProgress("Importing MIDI files...");
        const result = await invoke<{ added: number; duplicates: number; skipped: number }>(
          "import_playlist_midi", { playlistId, paths },
        );
        if (result.added > 0) flashCollectionButton(playlistNavRef.current);
        skipped += result.skipped;
        const library = await invoke<IndexedLibrary>("get_indexed_library");
        setLibraryIndex(library);
        await Promise.all([refreshPlaylists(), refreshPlaylistSongs(playlistId)]);
        const summary = [
          result.added ? `Added ${result.added} to the playlist and library.` : "",
          result.duplicates ? `${result.duplicates} already in the playlist.` : "",
          skipped ? `Skipped ${skipped} invalid or unreadable MIDI files.` : "",
        ].filter(Boolean).join(" ");
        setMessage(summary);
        showToast(summary);
      } finally {
        android?.releasePlaylistMidiFiles?.();
      }
    }, error => {
      const message = `Could not import MIDI files: ${String(error)}`;
      setMessage(message);
      showToast(message);
    });
  }

  async function removeFromPlaylist(songPath: string) {
    if (selectedPlaylist === "") return;
    try {
      await invoke("remove_song_from_playlist", { playlistId: selectedPlaylist, songPath });
      await refreshPlaylistSongs(selectedPlaylist);
      await refreshPlaylists();
      setMessage("Song removed from playlist.");
    } catch (error) { setMessage(String(error)); }
  }

  async function moveSongToPlaylist(songPath: string, targetPlaylistId: number) {
    if (selectedPlaylist === "" || targetPlaylistId === selectedPlaylist) return;
    const target = playlists.find(item => item.id === targetPlaylistId);
    try {
      const result = await invoke<string>("move_song_between_playlists", {
        sourcePlaylistId: selectedPlaylist,
        targetPlaylistId,
        songPath,
      });
      setMovingSongPath(null);
      await refreshPlaylistSongs(selectedPlaylist);
      await refreshPlaylists();
      setMessage(`${result} ${target ? `Moved to ${target.name}.` : ""}`);
    } catch (error) { setMessage(`Move failed: ${String(error)}`); }
  }

  function beginPlaylistDrag(index: number, event: ReactPointerEvent<HTMLButtonElement>) {
    event.preventDefault();
    playlistOrderRef.current = [...playlistSongs];
    playlistDragIndexRef.current = index;
    setDraggingPlaylistIndex(index);
    playlistListRef.current?.setPointerCapture(event.pointerId);
  }

  function movePlaylistDragAt(clientY: number) {
    if (playlistDragIndexRef.current === null || !playlistListRef.current) return;
    const rows = Array.from(playlistListRef.current.querySelectorAll(".playlist-track")) as HTMLElement[];
    const target = rows.findIndex(row => {
      const rect = row.getBoundingClientRect();
      return clientY >= rect.top && clientY <= rect.bottom;
    });
    if (target >= 0) movePlaylistDrag(target);
  }

  function movePlaylistDrag(to: number) {
    const from = playlistDragIndexRef.current;
    const current = playlistOrderRef.current;
    if (from === null || from === to || to < 0 || to >= current.length) return;
    const reordered = [...current];
    const [item] = reordered.splice(from, 1);
    reordered.splice(to, 0, item);
    playlistOrderRef.current = reordered;
    playlistDragIndexRef.current = to;
    setPlaylistSongs(reordered);
    setDraggingPlaylistIndex(to);
  }

  async function finishPlaylistDrag() {
    const wasDragging = playlistDragIndexRef.current !== null;
    playlistDragIndexRef.current = null;
    setDraggingPlaylistIndex(null);
    if (!wasDragging || selectedPlaylist === "") return;
    const orderedPaths = [...playlistOrderRef.current];
    try {
      await invoke("reorder_playlist_songs", { playlistId: selectedPlaylist, songPaths: orderedPaths });
      await refreshPlaylists();
      setMessage("Playlist order saved.");
    } catch (error) {
      setMessage(`Playlist reorder failed: ${String(error)}`);
      await refreshPlaylistSongs(selectedPlaylist);
    }
  }

  function closePlaylistTools() {
    if (playlistToolsRef.current) playlistToolsRef.current.open = false;
  }

  function queueMixerProfileSave(key: string, snapshot: MixerChannel[]) {
    const value = JSON.stringify(snapshot);
    const save = mixerSaveQueueRef.current.catch(() => undefined).then(async () => {
      if (mixerProfileSnapshot.current.key === key && mixerProfileSnapshot.current.value === value) return;
      await invoke("apply_mixer", { channels: snapshot });
      await invoke("save_mixer_profile", { songKey: key, channels: snapshot });
      mixerProfileSnapshot.current = { key, value };
      setProfileState("All 16 channels saved automatically");
    });
    mixerSaveQueueRef.current = save;
    return save;
  }

  function cancelPlaybackProfileSaveTimer() {
    if (playbackSaveTimerRef.current !== null) {
      window.clearTimeout(playbackSaveTimerRef.current);
      playbackSaveTimerRef.current = null;
    }
  }

  function queuePlaybackProfileSave(semitones: number, applyTranspose = false) {
    cancelPlaybackProfileSaveTimer();
    const snapshot = {
      songKey, tempo, tempoOverride: tempoOverrideActive, transpose: semitones,
      masterVolume, mainOutputDelayMs, monitorOutputDelayMs,
    };
    const value = JSON.stringify([tempo, tempoOverrideActive, semitones, masterVolume, mainOutputDelayMs, monitorOutputDelayMs]);
    const save = playbackSaveQueueRef.current.catch(() => undefined).then(async () => {
      if (applyTranspose) await invoke("set_midi_transpose", { semitones });
      if (!snapshot.songKey || !playbackProfileReady) return;
      if (playbackProfileSnapshot.current.key === snapshot.songKey && playbackProfileSnapshot.current.value === value) return;
      await invoke("save_song_playback_profile", snapshot);
      playbackProfileSnapshot.current = { key: snapshot.songKey, value };
      setProfileState("Playback profile saved");
    });
    playbackSaveQueueRef.current = save;
    return save;
  }

  async function loadLibrarySong(songPath: string, skipOutgoingSave = false, soundfontsOverride?: SoundFontEntry[], resetSong = false) {
    eqDialogRef.current?.close();
    cancelMixerTilePress();
    setBusy(true);
    setLiveChannelMix(null);
    setPlaybackStopped(false);
    setChordTimeline([]);
    setKeyTimeline([]);
    dockWasPlayingRef.current = false;
    setPlaybackProfileReady(false);
    setMixerProfileReady(false);
    cancelPlaybackProfileSaveTimer();
    try {
      // Cancel any pending debounce and flush the outgoing song before
      // changing the active song key or replacing its channel snapshot.
      if (mixerSaveTimerRef.current !== null) {
        window.clearTimeout(mixerSaveTimerRef.current);
        mixerSaveTimerRef.current = null;
      }
      if (!skipOutgoingSave && songKey && info.initialized && info.midi_loaded) {
        if (playbackProfileReady) await queuePlaybackProfileSave(transposeRef.current);
        // Finish any autosave callback that already started before persisting
        // the freshest React snapshot for the outgoing song.
        await mixerSaveQueueRef.current.catch(() => undefined);
        await queueMixerProfileSave(songKey, channels);
      }
      // Do not query the incoming profile until every earlier write has settled.
      await mixerSaveQueueRef.current.catch(() => undefined);
      await playbackSaveQueueRef.current.catch(() => undefined);
      const result = await invoke<string>("load_midi", { path: songPath, fadeMs: playbackFadeMs, resetSong });
      seekRequestRef.current = null;
      setSeekPreview(null);
      if (resetSong) {
        localStorage.removeItem(`gnsynth-instrument-overrides:${songPath}`);
        setSongMixerLocked(songPath, false);
      }
      const [keyResult, chordResult] = await Promise.all([
        invoke<DetectedMidiKey[]>("detect_midi_key", { path: songPath }).catch(() => []),
        invoke<MidiChordCue[]>("analyze_midi_chords", { path: songPath }).catch(() => []),
      ]);
      setKeyTimeline(keyResult);
      setChordTimeline(chordResult);
      const profile = await invoke<MixerChannel[]>("get_mixer_profile", { songKey: songPath });
      await invoke("apply_mixer", { channels: profile });
      setChannels(profile);
      // Restore only explicit per-song overrides. Unassigned channels inherit
      // the current highest-priority SoundFont without saving that default as
      // a manual override.
      // Read the saved intent BEFORE the backend replaces unavailable paths
      // with null/default. The applied profile alone cannot tell us whether a
      // channel was intentionally unassigned or had a missing saved SoundFont.
      const savedSfProfile = await invoke<(string | null)[]>("get_song_soundfont_profile", { songKey: songPath });
      const availableSoundfontPaths = new Set((soundfontsOverride ?? soundfonts).map(sf => sf.path));
      const unavailableSavedChannels = savedSfProfile.map(path => Boolean(path && !availableSoundfontPaths.has(path)));
      const [sfProfile, sfStatuses] = await invoke<[(string | null)[], string[]]>("assign_missing_song_soundfonts", { songKey: songPath });
      setChannelSoundfonts(sfProfile);
      setChannelSoundfontStatus(sfStatuses.map((status, index) => unavailableSavedChannels[index] ? "UNAVAILABLE · AUTOMATIC" : status));
      const soundfontApplyMessage = `Restored explicit SoundFont overrides; unassigned channels inherit library priority.`;
      const [detectedPercussion, detectedBass, detectedVoiceMelody] = await Promise.all([
        invoke<boolean[]>("get_detected_percussion_channels"),
        invoke<boolean[]>("get_detected_bass_channels"),
        invoke<number | null>("get_detected_voice_melody_channel"),
      ]);
      const savedPercussionModes = await invoke<(boolean | null)[]>("get_song_percussion_modes", { songKey: songPath });
      await invoke("apply_song_percussion_modes", { channelModes: savedPercussionModes });
      setDetectedPercussionChannels(detectedPercussion);
      setDetectedBassChannels(detectedBass);
      setDetectedVoiceMelodyChannel(detectedVoiceMelody);
      setPercussionModes(savedPercussionModes);
      const restoredInstruments = readSongInstrumentOverrides(songPath);
      for (const [channel, instrument] of restoredInstruments.entries()) {
        if (!instrument.enabled) continue;
        try {
          await invoke("set_channel_instrument_override", { channel, enabled: true, program: instrument.program });
        } catch (error) {
          restoredInstruments[channel] = { ...instrument, enabled: false };
          console.warn(`Could not restore instrument override for channel ${channel + 1}`, error);
        }
      }
      setInstrumentOverrides(restoredInstruments);
      const live = await invoke<LiveLyrics>("get_live_lyrics");
      const [savedPlayback, globalMaster] = await Promise.all([
        invoke<{ tempo: number; tempoOverride: boolean; transpose: number; masterVolume: number; mainOutputDelayMs: number | null; monitorOutputDelayMs: number | null } | null>("get_song_playback_profile", { songKey: songPath }),
        invoke<number>("get_master_volume")
      ]);
      const detectedTempo = live.detectedTempo || 120;
      const hasTempoOverride = savedPlayback?.tempoOverride ?? false;
      const restoredTempo = hasTempoOverride ? (savedPlayback?.tempo ?? detectedTempo) : detectedTempo;
      const restoredTranspose = savedPlayback?.transpose ?? 0;
      const restoredMaster = savedPlayback?.masterVolume ?? globalMaster;
      // Output synchronization is an app-wide preference, never a per-song value.
      // Always restore the global settings so loading a song cannot reset/override them.
      const globalDelays = await invoke<OutputDelaySettings>("get_output_delays");
      const restoredMainDelay = globalDelays.mainOutputDelayMs;
      const restoredMonitorDelay = globalDelays.monitorOutputDelayMs;
      mixerProfileSnapshot.current = { key: songPath, value: JSON.stringify(profile) };
      playbackProfileSnapshot.current = {
        key: songPath,
        value: JSON.stringify([restoredTempo, hasTempoOverride, restoredTranspose, restoredMaster, restoredMainDelay, restoredMonitorDelay]),
      };
      // Preserve the MIDI file native tempo map by default. Apply a constant
      // override only when the user explicitly saved a tempo edit.
      if (hasTempoOverride && savedPlayback?.tempo != null) {
        await invoke("set_midi_tempo", { bpm: restoredTempo });
      }
      await invoke("set_midi_transpose", { semitones: restoredTranspose });
      await invoke("set_master_volume", { percent: restoredMaster, persistGlobal: false });
      setLyrics(live);
      setSongKey(songPath);
      setTempo(restoredTempo);
      setTempoDraft(formatTempoDraft(restoredTempo));
      setTempoOverrideActive(hasTempoOverride);
      transposeRef.current = restoredTranspose;
      setTranspose(restoredTranspose);
      setMasterVolume(restoredMaster);
      setMasterVolumeReady(true);
      setMainOutputDelayMs(restoredMainDelay);
      setMonitorOutputDelayMs(restoredMonitorDelay);
      setOutputDelaysReady(true);
      setProfileState("Mixer, SoundFont, tempo, transpose, master + output sync restored for this song");
      setMessage(result + " " + soundfontApplyMessage + " Next playlist track will load after this song finishes; playback will remain stopped.");
      await refreshStatus();
      // Only now may the debounced autosaver write. This prevents the restored
      // profile from being written under the previous song's key during awaits.
      setMixerProfileReady(true);
      setPlaybackProfileReady(true);
      return true;
    } catch (error) {
      // Loading a replacement stops the previous native MIDI player first.
      // Keep the dock honest if the new file fails its preflight/load stage.
      setPlaybackStopped(true);
      setMessage(`Could not load MIDI: ${String(error)}`);
      try { await refreshStatus(); } catch { /* Preserve the MIDI load error. */ }
      return false;
    }
    finally { setBusy(false); }
  }

  function confirmResetSong() {
    if (busy || !info.midi_loaded || !songKey) return;
    const path = songKey;
    askForConfirmation("Reset song?", "Playback will stop and the song will reload with its default mixer and playback settings.", async () => {
      if (await loadLibrarySong(path, true, undefined, true)) {
        setPlaybackStopped(true);
        setMessage("Song reset to its default settings.");
      }
    }, "Reset song");
  }

  async function resetLibrarySong(song: SongEntry) {
    setLibraryBrowseStatus("");
    const reset = async () => {
      if (song.path === songKey && info.midi_loaded) {
        if (!await loadLibrarySong(song.path, true, undefined, true)) {
          throw new Error("The song could not reload with its default settings.");
        }
      } else {
        await invoke("reset_saved_song", { songKey: song.path });
        localStorage.removeItem(`gnsynth-instrument-overrides:${song.path}`);
        setSongMixerLocked(song.path, false);
      }
      setSavedLibrarySongs(current => {
        const updated = new Set(current);
        updated.delete(song.path);
        return updated;
      });
      setLibraryBrowseStatus(`Reset saved settings for ${song.title}.`);
    };
    if (song.path !== songKey || !info.midi_loaded) {
      await runFileOperation(reset, error => setLibraryBrowseStatus(String(error)));
      return;
    }
    try {
      await reset();
    } catch (error) {
      setLibraryBrowseStatus(String(error));
    }
  }

  async function backupAllSongStates() {
    try {
      await flushCurrentSongProfileState();
      const path = await save({ defaultPath: "PixelSynth-All-Songs.gn", filters: [{ name: "Pixel Synth All Songs Backup", extensions: ["gn"] }] });
      if (!path) return;
      setMessage(await invoke<string>("export_all_song_states_file", { path }));
    } catch (error) { setMessage(`All-songs backup failed: ${String(error)}`); }
  }

  async function importAllSongStates() {
    const path = await open({ multiple: false, directory: false, filters: [{ name: "Pixel Synth All Songs Backup", extensions: ["gn"] }] });
    if (typeof path !== "string") return;
    try {
      if (mixerSaveTimerRef.current !== null) { window.clearTimeout(mixerSaveTimerRef.current); mixerSaveTimerRef.current = null; }
      await mixerSaveQueueRef.current.catch(() => undefined);
      const result = await invoke<string>("import_all_song_states_file", { path });
      if (songKey) {
        setMixerProfileReady(false);
        setPlaybackProfileReady(false);
        await loadLibrarySong(songKey, true);
      }
      setMessage(result);
    } catch (error) {
      setMessage(`All-songs import failed: ${String(error)}`);
      setMixerProfileReady(true);
      setPlaybackProfileReady(true);
    }
  }

  // Keep LAN song selection on the exact same load path as the desktop LOAD
  // button, while always using the latest React state snapshot.
  const requestRemotePlayback = useEffectEvent(async (action: "play" | "play_song" | "load", path?: string, wasPlaying?: boolean) => {
    if (busy || stoppingRef.current || confirmDialog) return;
    const target = action === "play" ? undefined : path;
    if (action !== "play" && !target) return;
    const run = async () => {
      if (target && !await loadLibrarySong(target)) return;
      if (action === "load") return;
      await invoke("play_midi");
      setPlaybackStopped(false);
      setMessage("Remote playback started.");
    };
    if (!wasPlaying && !lyrics.playing && !dockWasPlayingRef.current) {
      await run();
      return;
    }
    const verb = action === "load" ? "load" : "play";
    const request = target ? `${verb} “${songTitleForPath(target)}”` : "restart the current song";
    setConfirmDialog(current => current ?? {
      title: "Web playback request",
      message: `A song is playing. Allow the web controller to ${request}?`,
      confirmLabel: target ? (action === "load" ? "STOP & LOAD" : "STOP & PLAY") : "RESTART",
      action: run,
    });
  });

  async function changeTempo(value: number) {
    const next = Math.min(300, Math.max(30, Number.isFinite(value) ? Math.round(value) : 120));
    setTempo(next);
    setTempoDraft(formatTempoDraft(next));
    setTempoOverrideActive(true);
    try { setMessage(await invoke<string>("set_midi_tempo", { bpm: next })); }
    catch (error) { setMessage(String(error)); }
  }

  function formatTempoDraft(value: number) {
    return String(Math.min(999, Math.max(0, Math.round(value))));
  }

  function commitTempoDraft() {
    if (!tempoDraft || Number(tempoDraft) === Number(formatTempoDraft(tempo))) {
      setTempoDraft(formatTempoDraft(tempo));
      return;
    }
    void changeTempo(Number(tempoDraft));
  }

  async function changeTranspose(value: number) {
    if (busy || !playbackProfileReady) return;
    transposeRef.current = value;
    setTranspose(value);
    try {
      await queuePlaybackProfileSave(value, true);
      if (detectedKey) setMessage("Key changed to " + transposedNote(detectedKey.tonic, value) + " " + detectedKey.mode + ".");
    }
    catch (error) { setMessage(String(error)); }
  }

  const changeTransposeRef = useRef(changeTranspose);
  changeTransposeRef.current = changeTranspose;


  function seekTo(value: number) {
    const request = { target: value, songTitle: lyrics.songTitle, acceptUntil: Infinity };
    seekRequestRef.current = request;
    setSeekPreview(value);
    seekQueueRef.current = seekQueueRef.current.then(async () => {
      if (seekRequestRef.current !== request) return;
      try {
        setMessage(await invoke<string>("seek_midi", { seconds: value }));
        request.acceptUntil = performance.now() + 1000;
      } catch (error) {
        if (seekRequestRef.current === request) {
          seekRequestRef.current = null;
          setSeekPreview(null);
        }
        setMessage(String(error));
      }
    });
  }

  function formatTime(value: number) {
    const safe = Math.max(0, Math.floor(value || 0));
    return `${Math.floor(safe / 60)}:${String(safe % 60).padStart(2, "0")}`;
  }

  async function panicMidi() {
    try {
      const result = await invoke<string>("panic_midi");
      await refreshStatus();
      const live = await invoke<LiveLyrics>("get_live_lyrics");
      setLyrics(live);
      setMessage(result);
    } catch (error) { setMessage(String(error)); }
  }


  function updateChannel(index: number, patch: Partial<MixerChannel>) {
    if (mixerLocked) return;
    setChannels(current => current.map((channel, i) => i === index ? {
      ...channel,
      ...patch,
      volumeOverride: patch.volume !== undefined || channel.volumeOverride,
      panOverride: patch.pan !== undefined || channel.panOverride,
    } : channel));
  }

  function applyQuickMute() {
    const percussion = channels.map((_, index) =>
      percussionModes[index] ?? (info.midi_loaded ? detectedPercussionChannels[index] : index === 9)
    );
    const bass = channels.map((_, index) => {
      if (index === voiceMelodyChannel || percussion[index]) return false;
      const override = instrumentOverrides[index];
      if (override?.enabled) return (override.program >= 32 && override.program <= 39) || override.program === 43 || override.program === 87;
      return info.midi_loaded && detectedBassChannels[index];
    });
    const hasBass = bass.some(Boolean);
    setChannels(current => current.map((channel, index) =>
      index !== voiceMelodyChannel && (percussion[index] || (hasBass ? bass[index] : index === 1))
        ? channel
        : { ...channel, muted: true }
    ));
  }

  function unmuteAllChannels() {
    // One-shot action, deliberately not a toggle or persistent button state.
    setChannels(current => current.map(channel => ({ ...channel, muted: false })));
    setMessage("All mixer channels unmuted.");
  }

  async function updateChannelSoundfont(index: number, selectedPath: string) {
    if (mixerLocked) return;
    const resolvedSelection = selectedPath === PRIORITY_DEFAULT ? null : (selectedPath || null);
    // Sanitize every assignment before applying. A stale assignment on another
    // channel must never block this channel's real-time change.
    const availablePaths = new Set(soundfonts.map(sf => sf.path));
    const updated = channelSoundfonts.map((path, i) => {
      const next = i === index ? resolvedSelection : path;
      return next && !availablePaths.has(next) ? null : next;
    });
    const hadFallback = channelSoundfonts.some((path, i) => path !== null && !availablePaths.has(path));
    setChannelSoundfontStatus(current => current.map((status, i) => i === index ? "APPLYING…" : status));
    if (!songKey || !info.initialized || !info.midi_loaded) {
      setChannelSoundfonts(updated);
      setChannelSoundfontStatus(current => current.map((status, i) => i === index ? (resolvedSelection ? "SELECTED · NOT APPLIED" : "DEFAULT · NOT APPLIED") : status));
      return;
    }
    try {
      // Apply to FluidSynth immediately, then persist only the sanitized profile.
      const [routingMessage, appliedStatuses] = await invoke<[string, string[]]>("apply_song_soundfont_profile", { channelSoundfonts: updated });
      await invoke("save_song_soundfont_profile", { songKey, channelSoundfonts: updated });
      setChannelSoundfonts(updated);
      setChannelSoundfontStatus(appliedStatuses);
      setProfileState("Per-channel SoundFont routing applied and saved");
      setMessage(`${routingMessage}${hadFallback ? " Missing saved assignments on other channels were switched to the priority default." : ""}`);
    } catch (error) {
      setChannelSoundfontStatus(current => current.map((status, i) => i === index ? "FAILED · NOT APPLIED" : status));
      setMessage(`SoundFont routing failed: ${String(error)}`);
    }
  }

  async function updateChannelInstrumentOverride(index: number, enabled: boolean, program: number) {
    if (mixerLocked) return;
    const safeProgram = Math.max(0, Math.min(127, program));
    if (!info.initialized || !info.midi_loaded) {
      setMessage(`Cannot change CH ${index + 1} program: load a MIDI song and initialize the audio engine first.`);
      return;
    }
    try {
      // Apply first. Only commit the UI/profile after FluidSynth confirms that
      // this channel can select the requested bank/program from loaded SoundFonts.
      await invoke("set_channel_instrument_override", { channel: index, enabled, program: safeProgram });
      const updated = instrumentOverrides.map((item, i) => i === index ? { enabled, program: safeProgram } : item);
      setInstrumentOverrides(updated);
      if (songKey) localStorage.setItem(`gnsynth-instrument-overrides:${songKey}`, JSON.stringify(updated));
      setMessage(enabled ? `CH ${index + 1}: instrument override enabled.` : `CH ${index + 1}: original MIDI instrument automation restored.`);
    } catch (error) {
      const reason = error instanceof Error ? error.message : String(error);
      setMessage(`CH ${index + 1} program change failed: ${reason}`);
    }
  }

  useEffect(() => {
    let cancelled = false;
    if (!info.initialized || !soundfonts.some(sf => sf.id !== null)) {
      setAvailableSoundFontPrograms([]);
      return;
    }
    invoke<{ program: number; name: string }[]>("list_common_soundfont_programs")
      .then(programs => { if (!cancelled) setAvailableSoundFontPrograms(programs); })
      .catch(error => { if (!cancelled) { setAvailableSoundFontPrograms([]); console.warn("Could not enumerate common SoundFont presets", error); } });
    return () => { cancelled = true; };
  }, [info.initialized, soundfonts]);

  async function updateChannelPercussionMode(index: number, selectedMode: string) {
    if (mixerLocked) return;
    const mode: boolean | null = selectedMode === "percussion" ? true : selectedMode === "melodic" ? false : null;
    const updated = percussionModes.map((value, i) => i === index ? mode : value);
    setPercussionModes(updated);
    if (!songKey || !info.initialized || !info.midi_loaded) return;
    try {
      await invoke<string>("apply_song_percussion_modes", { channelModes: updated });
      await invoke<string>("save_song_percussion_modes", { songKey, channelModes: updated });
      setProfileState("Per-channel melodic/percussion modes applied and saved");
      setMessage(`Channel ${index + 1}: ${mode === null ? "automatic detection" : mode ? "percussion" : "melodic"} mode applied.`);
    } catch (error) {
      setMessage(`Channel mode change failed: ${String(error)}`);
    }
  }

  useEffect(() => {
    if (!mixerProfileReady || !songKey || !info.initialized || !info.midi_loaded) return;
    const keyAtSchedule = songKey;
    const snapshot = channels.map(channel => ({ ...channel }));
    const timer = window.setTimeout(async () => {
      if (mixerSaveTimerRef.current === timer) mixerSaveTimerRef.current = null;
      // A song switch may have started while this debounce was waiting.
      if (!mixerProfileReady || keyAtSchedule !== songKey) return;
      try {
        // Enqueue apply + persist as one operation. Song switching can then
        // reliably wait for an in-flight autosave rather than racing its gap.
        await queueMixerProfileSave(keyAtSchedule, snapshot);
      } catch (error) {
        setProfileState(`Mixer save/apply issue: ${String(error)}`);
      }
    }, 300);
    mixerSaveTimerRef.current = timer;
    return () => {
      window.clearTimeout(timer);
      if (mixerSaveTimerRef.current === timer) mixerSaveTimerRef.current = null;
    };
  }, [channels, songKey, info.initialized, info.midi_loaded, mixerProfileReady]);

  useEffect(() => {
    let active = true;
    (async () => {
      let library: StartupResult = "not_run";
      let audio: StartupResult = "not_run";
      let libraryError: AlphaStartupReport["libraryError"] = null;
      const startupStarted = performance.now();
      let libraryMs: number | null = null;
      let audioStarted: number | null = null;
      let audioMs: number | null = null;
      try {
        if (window.GNSynthAndroid) {
          // Android can display the WebView while native setup is still installing the stock SoundFont.
          await waitForBackend();
          if (!active) return;
          setStartupStep("Indexing MIDI library…");
          const libraryStarted = performance.now();
          try {
            const archivePath = await requestAndroidPicker("getStarterLibrary");
            if (!active) return;
            if (archivePath) {
              await invoke("index_starter_library", { archivePath });
              library = "ok";
            }
            if (active) setStarterLibraryInstalled(Boolean(archivePath));
          } catch (error) {
            library = "failed";
            libraryError = midiIndexErrorCode(error);
            if (active) {
              setStarterLibraryInstalled(false);
              setStarterLibraryStatus(`Starter library could not be indexed: ${String(error)}`);
            }
          } finally {
            libraryMs = performance.now() - libraryStarted;
          }
          if (!active) return;
          try {
            const directory = await requestAndroidPicker("getSharedMidiFolder");
            if (active) setSharedMidiFolder(directory);
            await invoke("scan_shared_midi_library", { directory });
          } catch (error) {
            if (active) setSharedMidiStatus(`Could not scan the shared folder: ${String(error)}`);
          }
        }
        setStartupStep("Loading indexed MIDI library…");
        try {
          const cached = await invoke<IndexedLibrary>("get_indexed_library");
          if (!active) return;
          setLibraryFolder(cached.directory);
          setLibraryIndex(cached);
        } catch (error) {
          if (active) setLibraryStartupError(current => current || `MIDI library could not be loaded: ${String(error)}`);
        }
        if (!active) return;
        try {
          const gain = await invoke<number>("get_output_gain_db");
          if (!active) return;
          savedOutputGainRef.current = gain;
          setOutputGainDb(gain);
          setOutputGainReady(true);
        } catch (error) {
          if (active) setMessage(`Could not load output gain: ${String(error)}`);
        }
        if (!active) return;
        try {
          const [master, delays] = await Promise.all([
            invoke<number>("get_master_volume"),
            invoke<OutputDelaySettings>("get_output_delays"),
            refreshPlaylists(), refreshProfiles(), refreshMidiOutputDevices(),
            invoke<boolean>("get_midi_output_level")
              .then(enabled => { if (active) setMidiOutputLevel(enabled); })
              .catch(error => { if (active) setMidiOutputLevelError(String(error)); }),
            invoke<ForceMidiOut>("get_force_midi_out")
              .then(settings => { if (active) setForceMidiOut(settings); })
              .catch(error => { if (active) setForceMidiOutError(String(error)); }),
            invoke<WifiMidiSettings[]>("get_wifi_midi_settings")
              .then(outputs => { if (active) setWifiMidiOutputs(outputs); })
              .catch(error => { if (active) setWifiMidiError(String(error)); }),
            window.GNSynthAndroid && invoke<boolean>("get_virtual_midi_enabled")
              .then(enabled => { if (active) setVirtualMidiEnabled(enabled); })
              .catch(error => { if (active) setVirtualMidiMessage(String(error)); }),
          ]);
          if (!active) return;
          setMasterVolume(master); setMasterVolumeReady(true);
          setMainOutputDelayMs(delays.mainOutputDelayMs); setMonitorOutputDelayMs(delays.monitorOutputDelayMs); setOutputDelaysReady(true);
        } catch (settingsError) {
          if (active) setMessage(`Startup settings could not all be loaded: ${String(settingsError)}`);
        }
        if (!active) return;

        setStartupStep("Initializing audio engine…");
        audioStarted = performance.now();
        audio = "failed";
        const routing = advancedAudio ? await refreshAudioDevices() : {
          mainDeviceId: audioDeviceDesiredRef.current.main,
          monitorDeviceId: audioDeviceDesiredRef.current.monitor,
        };
        const result = await invoke<string>("engine_initialize", { mainDeviceId: routing.mainDeviceId, monitorDeviceId: routing.monitorDeviceId, automaticOutput: !advancedAudio });
        audio = "ok";
        audioMs = performance.now() - audioStarted;
        audioEngineReadyRef.current = true;
        const desiredDuringStartup = audioDeviceDesiredRef.current;
        let startupMessage = result;
        let activeRouting = { main: routing.mainDeviceId, monitor: routing.monitorDeviceId };
        if (desiredDuringStartup.main !== routing.mainDeviceId || desiredDuringStartup.monitor !== routing.monitorDeviceId) {
          try {
            startupMessage = await invoke<string>("set_audio_output_devices", {
              automaticOutput: !advancedAudio,
              mainDeviceId: desiredDuringStartup.main || null,
              monitorDeviceId: desiredDuringStartup.monitor || null,
            });
            activeRouting = { ...desiredDuringStartup };
          } catch (deviceError) {
            const detail = `Audio engine started, but the device selection made during startup could not be applied: ${String(deviceError)}`;
            setAudioDeviceError(String(deviceError));
            setMainDeviceId(activeRouting.main);
            setMonitorDeviceId(activeRouting.monitor);
            audioDeviceDesiredRef.current = activeRouting;
            localStorage.setItem("pixel-synth-main-output", activeRouting.main);
            localStorage.setItem("pixel-synth-monitor-output", activeRouting.monitor);
            startupMessage = detail;
          }
        }
        audioDeviceAppliedRef.current = { ...activeRouting };
        setStartupStep("Loading SoundFonts and mixer state…");
        if (active) {
          setMessage(startupMessage); setEngineError("");
          await refreshStatus();
          await refreshSoundfonts();
          await invoke<string>("start_lan_server", { port: 8787 }).then(setServerUrl).catch(error => setMessage(`LAN lyrics server could not start: ${String(error)}`));
        }
      } catch (error) {
        if (active) {
          const detail = `Startup issue: ${String(error)}`;
          setEngineError(detail); setMessage(detail);
        }
      } finally {
        if (active) {
          if (alphaDiagnosticsAvailable) setAlphaStartupReport({
            library, audio, startupMs: performance.now() - startupStarted, libraryMs,
            audioMs: audioMs ?? (audioStarted === null ? null : performance.now() - audioStarted),
            libraryError,
          });
          setStartupStep("Ready");
          setStartupLoading(false);
        }
      }
    })();
    return () => { active = false; };
  }, [alphaDiagnosticsAvailable]);

  useEffect(() => {
    if (alphaDiagnosticsEnabled && alphaStartupReport) {
      window.GNSynthAndroid?.reportAlphaStartup?.(JSON.stringify(alphaStartupReport));
    }
  }, [alphaDiagnosticsEnabled, alphaStartupReport]);


  const fadeAndClose = useEffectEvent(async () => {
    autoAdvanceHandledRef.current = songKey;
    await invoke<string>("stop_midi", { fadeMs: playbackFadeMs });
    setPlaybackStopped(true);
    await getCurrentWindow().close();
  });

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let active = true;
    void listen("close-confirmation-required", () => {
      askForConfirmation(
        "Close Pixel Synth?",
        "A song is currently playing. Stop playback and close Pixel Synth?",
        () => fadeAndClose(),
        "STOP & CLOSE APP"
      );
    }).then(fn => { if (active) unlisten = fn; else fn(); });
    return () => { active = false; unlisten?.(); };
  }, []);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let active = true;
    void listen<{ action: string; value?: number; path?: string; wasPlaying?: boolean; id?: string; code?: string; address?: string }>("lan-control", async event => {
      const { action, value, path } = event.payload;
      try {
        if (action === "request_access" && event.payload.id && event.payload.code) {
          await requestWebAccess(event.payload.id, event.payload.code, event.payload.address || "on the local network");
        }
        else if (action === "cancel_access") {
          setConfirmDialog(dialog => dialog?.accessId && dialog.accessId === event.payload.id ? null : dialog);
        }
        else if (action === "play" || action === "play_song" || action === "load") {
          await requestRemotePlayback(action, path, event.payload.wasPlaying);
        }
        else if (action === "stop") { await stopPlayback(); }
        else if (action === "queue" && path) { enqueueSongRef.current(path); }
        else if (action === "tempo" && value !== undefined) {
          await changeTempo(value);
        }
        else if (action === "transpose" && value !== undefined) { await changeTransposeRef.current(value); }
        else if (action === "volume" && value !== undefined) { await invoke("set_master_volume", { percent: value, persistGlobal: false }); setMasterVolume(value); }
        else if (action === "gain" && value !== undefined) {
          await invoke("set_output_gain_db", { dbValue: value });
          savedOutputGainRef.current = value;
          setOutputGainDb(value);
        }
        else if (action === "seek" && value !== undefined) { await invoke("seek_midi", { seconds: value }); }
      } catch (error) { setMessage(`Remote control issue: ${String(error)}`); }
    }).then(fn => { if (active) unlisten = fn; else fn(); });
    return () => { active = false; unlisten?.(); };
  }, []);

  useEffect(() => {
    setSelectedPlaylistSong(null);
    if (selectedPlaylist === "") { setPlaylistSongs([]); return; }
    void refreshPlaylistSongs(selectedPlaylist);
  }, [selectedPlaylist]);

  useEffect(() => {
    if (!preferencesOpen) return;
    window.GNSynthAndroid?.refreshStatusBarOverlap?.();
    setPreferencesPrepared(true);
  }, [preferencesOpen]);

  useEffect(() => {
    if (startupLoading || preferencesPrepared) return;
    if (typeof window.requestIdleCallback === "function") {
      const idle = window.requestIdleCallback(() => setPreferencesPrepared(true), { timeout: 1500 });
      return () => window.cancelIdleCallback(idle);
    }
    const timer = window.setTimeout(() => setPreferencesPrepared(true), 350);
    return () => window.clearTimeout(timer);
  }, [startupLoading, preferencesPrepared]);

  useEffect(() => {
    if (!playedSongsOpen) {
      setSelectedPlayedSong(null);
      return;
    }
    const dialog = playedSongsDialogRef.current;
    if (dialog && !dialog.open) dialog.showModal();
    let active = true;
    let timer: number | undefined;
    async function refreshPlayedSongs() {
      try {
        const history = await invoke<PlayedSong[]>("list_played_songs");
        if (active) {
          setPlayedSongs(history);
          setPlayedSongsError("");
        }
      } catch {
        if (active) setPlayedSongsError("Could not read playback history.");
      } finally {
        if (active) timer = window.setTimeout(refreshPlayedSongs, 1000);
      }
    }
    void refreshPlayedSongs();
    return () => { active = false; window.clearTimeout(timer); };
  }, [playedSongsOpen]);

  useEffect(() => {
    const closeToolsOnOutsideTap = (event: PointerEvent) => {
      const menu = playlistToolsRef.current;
      if (menu?.open && event.target instanceof Node && !menu.contains(event.target)) {
        menu.open = false;
      }
    };
    document.addEventListener("pointerdown", closeToolsOnOutsideTap, true);
    return () => document.removeEventListener("pointerdown", closeToolsOnOutsideTap, true);
  }, []);

  useEffect(() => { playlistOrderRef.current = [...playlistSongs]; }, [playlistSongs]);

  useEffect(() => {
    if (selectedPlaylist === "") { setPlaylistAutoplay(false); return; }
    setPlaylistAutoplay(localStorage.getItem(`pixel-synth-playlist-autoplay-${selectedPlaylist}`) === "true");
  }, [selectedPlaylist]);

  useEffect(() => {
    let active = true;
    if (playlistSongs.length === 0) { setPlaylistDurations({}); return; }
    invoke<Record<string, number>>("get_midi_durations", { songPaths: playlistSongs })
      .then(result => { if (active) setPlaylistDurations(result ?? {}); })
      .catch(error => { if (active) setMessage(`Could not read playlist song durations: ${String(error)}`); });
    return () => { active = false; };
  }, [playlistSongs]);

  useEffect(() => {
    if (!outputGainReady || outputGainDb === savedOutputGainRef.current) return;
    const timer = window.setTimeout(async () => {
      savedOutputGainRef.current = outputGainDb;
      try {
        setMessage(await invoke<string>("set_output_gain_db", { dbValue: outputGainDb }));
      } catch (error) {
        if (savedOutputGainRef.current === outputGainDb) savedOutputGainRef.current = null;
        setMessage(`Output gain issue: ${String(error)}`);
      }
    }, 120);
    return () => window.clearTimeout(timer);
  }, [outputGainDb, outputGainReady]);

  useEffect(() => {
    if (!outputDelaysReady) return;
    const timer = window.setTimeout(async () => {
      try {
        await invoke<string>("set_output_delays", {
          mainOutputDelayMs,
          monitorOutputDelayMs,
          persistGlobal: true,
        });
      } catch (error) { setMessage(`Output synchronization issue: ${String(error)}`); }
    }, 120);
    return () => window.clearTimeout(timer);
  }, [mainOutputDelayMs, monitorOutputDelayMs, outputDelaysReady, songKey]);

  useEffect(() => {
    if (!masterVolumeReady) return;
    const timer = window.setTimeout(async () => {
      try { setMessage(await invoke<string>("set_master_volume", { percent: masterVolume, persistGlobal: !songKey })); }
      catch (error) { setMessage(`Master volume issue: ${String(error)}`); }
    }, 120);
    return () => window.clearTimeout(timer);
  }, [masterVolume, masterVolumeReady]);

  useEffect(() => {
    if (!songKey || !playbackProfileReady || !info.initialized || !info.midi_loaded) return;
    const timer = window.setTimeout(async () => {
      try {
        await queuePlaybackProfileSave(transposeRef.current);
      } catch (error) { setProfileState(`Playback profile save issue: ${String(error)}`); }
    }, 250);
    playbackSaveTimerRef.current = timer;
    return () => {
      window.clearTimeout(timer);
      if (playbackSaveTimerRef.current === timer) playbackSaveTimerRef.current = null;
    };
  }, [songKey, tempo, tempoOverrideActive, transpose, masterVolume, mainOutputDelayMs, monitorOutputDelayMs, playbackProfileReady, info.initialized, info.midi_loaded]);

  // At the end of a playlist song, preload the next track; autoplay optionally starts it.
  useEffect(() => {
    const wasPlaying = wasPlayingRef.current;
    wasPlayingRef.current = lyrics.playing;
    if (!wasPlaying && lyrics.playing) autoAdvanceHandledRef.current = "";
    if (!wasPlaying || lyrics.playing || !songKey || lyrics.totalSeconds <= 0) return;
    if (lyrics.currentSeconds < lyrics.totalSeconds - 0.75) return; // Manual Stop is not an auto-advance.
    if (autoAdvanceHandledRef.current === songKey) return;
    if (!nextSong || busy || advancingRef.current || stoppingRef.current) return;
    autoAdvanceHandledRef.current = songKey;
    void advanceSong(playlistAutoplay);
  }, [lyrics.playing, lyrics.currentSeconds, lyrics.totalSeconds, songKey, nextSong, playlistAutoplay, busy]);

  useEffect(() => {
    let active = true;
    let timer: number | undefined;
    let playing = false;
    const refreshLyrics = async () => {
      const started = performance.now();
      try {
        const next = await invoke<LiveLyrics>("get_live_lyrics");
        if (!active) return;
        const seek = seekRequestRef.current;
        if (seek && (next.songTitle !== seek.songTitle || performance.now() >= seek.acceptUntil ||
            (Number.isFinite(seek.acceptUntil) && Math.abs(next.currentSeconds - seek.target) < 0.25))) {
          seekRequestRef.current = null;
          setSeekPreview(null);
        }
        const previous = liveLyricsRef.current;
        liveLyricsRef.current = next;
        playing = next.playing;
        if (dockWasPlayingRef.current !== next.playing) setPlaybackStopped(!next.playing);
        dockWasPlayingRef.current = next.playing;

        // The audio callback owns a repeating, sample-clocked beat schedule.
        // Re-anchor only at playback start, a real beat boundary, tempo change,
        // or when the user enables the metronome mid-song. Never reschedule on
        // every MIDI tick/UI poll: doing so overwrites pending clicks and jitters.
        const metronomeEnabledNow = metronomeEnabledRef.current;
        const metronomeJustEnabled = metronomeEnabledNow && !metronomeSchedulerEnabledRef.current;
        const beatChanged = !!previous && next.currentBeat !== previous.currentBeat;
        const beatTempoChanged = !!previous && Math.abs((next.beatDurationSeconds || 0.5) - (previous.beatDurationSeconds || 0.5)) > 0.002;
        const beatSignatureChanged = !!previous && next.beatsPerBar !== previous.beatsPerBar;
        const transportJumpedBack = !!previous && next.currentTick < previous.currentTick;
        if (metronomeEnabledNow && next.playing && (!previous?.playing || metronomeJustEnabled || beatChanged || beatTempoChanged || beatSignatureChanged || transportJumpedBack)) {
          const starting = !previous?.playing || transportJumpedBack;
          const nextBeat = starting ? Math.max(1, next.currentBeat || 1) : (Math.max(1, next.currentBeat || 1) % Math.max(1, next.beatsPerBar || 4)) + 1;
          const delaySeconds = starting ? 0 : Math.max(0, (next.beatDurationSeconds || 0.5) - (next.beatElapsedSeconds || 0));
          const intervalSeconds = Math.max(0.05, next.beatDurationSeconds || 0.5);
          void invoke("schedule_monitor_metronome", {
            delayMicros: Math.round(delaySeconds * 1_000_000),
            intervalMicros: Math.round(intervalSeconds * 1_000_000),
            beatNumber: nextBeat,
            beatsPerBar: Math.max(1, next.beatsPerBar || 4),
          }).catch(() => {});
        }
        metronomeSchedulerEnabledRef.current = metronomeEnabledNow;
        if (previous?.playing && !next.playing) {
          void invoke("cancel_monitor_metronome").catch(() => {});
        }

        // High-frequency transport snapshots update tiny visual targets directly.
        // Keep them out of React state so the whole workstation does not rerender ~30x/sec.
        const beatRoot = beatIndicatorRef.current;
        if (beatRoot) {
          const beatDuration = Math.max(0.001, next.beatDurationSeconds || (60 / Math.max(1, next.detectedTempo || 120)));
          const advance = next.playing ? Math.floor((next.beatElapsedSeconds + beatAdvanceRef.current / 1000) / beatDuration) : 0;
          const activeBeat = next.playing ? ((next.currentBeat - 1 + advance) % Math.max(1, next.beatsPerBar || 4)) : -1;
          for (let index = 0; index < beatRoot.children.length; index++) {
            beatRoot.children[index].classList.toggle("beat-active", index === activeBeat);
          }
        }
        const progressNode = dockProgressRef.current;
        if (progressNode) {
          const fraction = next.totalSeconds > 0 ? Math.min(1, Math.max(0, next.currentSeconds / next.totalSeconds)) : 0;
          const transform = `scaleX(${fraction})`;
          if (progressNode.style.transform !== transform) progressNode.style.transform = transform;
        }

        const semanticChanged = !previous || next.songTitle !== previous.songTitle || next.lyricsAvailable !== previous.lyricsAvailable || next.playing !== previous.playing || next.currentLine !== previous.currentLine || next.nextLine !== previous.nextLine || next.currentWordIndex !== previous.currentWordIndex || next.currentBeat !== previous.currentBeat || next.beatsPerBar !== previous.beatsPerBar || next.totalSeconds !== previous.totalSeconds || next.currentLineNumber !== previous.currentLineNumber || next.nextHighlightKind !== previous.nextHighlightKind || Math.ceil(next.nextHighlightSeconds ?? -1) !== Math.ceil(previous.nextHighlightSeconds ?? -1) || (next.channelInstruments || []).some((name, index) => name !== previous.channelInstruments?.[index]);
        const timeBucketChanged = !previous || Math.floor(next.currentSeconds * 4) !== Math.floor(previous.currentSeconds * 4);
        if (semanticChanged || timeBucketChanged) setLyrics(next);
      } catch { /* Engine may not be initialized yet. */ }
      finally {
        if (active) {
          const interval = playing || metronomeEnabledRef.current ? 33 : 120;
          timer = window.setTimeout(refreshLyrics, Math.max(0, interval - (performance.now() - started)));
        }
      }
    };
    void refreshLyrics();
    return () => { active = false; window.clearTimeout(timer); };
  }, []);

  const autoMixChannel = !desktopLayout && info.midi_loaded && !busy && selectedMobileMixerChannel !== null &&
    channels.some(channel => channel.channel === selectedMobileMixerChannel && (!channel.volumeOverride || !channel.panOverride))
    ? selectedMobileMixerChannel : null;
  // Freeze the mixer meters while its drawer closes so only the sheet moves.
  useEffect(() => {
    if (focusView || (desktopLayout && !desktopMixerExpanded && eqChannelIndex === null)) return;
    const fills = [
      ...Array.from(mixerSectionRef.current?.querySelectorAll<HTMLElement>("[data-meter-channel]") ?? []),
      ...Array.from(eqDialogRef.current?.querySelectorAll<HTMLElement>("[data-meter-channel]") ?? []),
    ];
    const indicators = mixerSectionRef.current?.querySelectorAll<HTMLElement>("[data-midi-out-channel]");
    const paintIndicators = (routed: boolean[], sending: boolean[]) => {
      indicators?.forEach(indicator => {
        const channel = Number(indicator.dataset.midiOutChannel);
        if (indicator.hidden === Boolean(routed[channel])) indicator.hidden = !routed[channel];
        indicator.classList.toggle("is-sending", Boolean(sending[channel]));
      });
    };
    const paintMeters = (main: number[], monitor: number[]) => {
      fills.forEach(fill => {
        const index = Number(fill.dataset.meterChannel);
        const values = fill.dataset.meterBus === "Monitor" ? monitor : main;
        const db = Number.isFinite(values[index]) ? values[index] : -60;
        const level = Math.max(0, Math.min(1, (db + 60) / 60)).toFixed(3);
        if (fill.style.getPropertyValue("--peak-level") === level) return;
        fill.style.setProperty("--peak-level", level);
      });
    };
    if (!info.initialized) {
      paintMeters([], []);
      paintIndicators([], []);
      return;
    }
    let active = true;
    const poll = async () => {
      if (meterPollBusy.current || (!desktopLayout && eqChannelIndex === null &&
        (closingDrawer === "mixer" || mobileDrawer !== "mixer"))) return;
      meterPollBusy.current = true;
      try {
        const [main, routed, sending, monitor, mix, bank] = await invoke<[
          number[], boolean[], boolean[], number[], [number, number] | null, [number, number][] | null,
        ]>(
          "get_mixer_indicators", { channel: autoMixChannel, allChannels: desktopLayout && desktopMixerExpanded && info.midi_loaded },
        );
        if (active) {
          paintMeters(main, monitor);
          paintIndicators(routed, sending);
          const values = bank ?? (mix && autoMixChannel !== null
            ? Array.from({ length: 16 }, (_, index) => index === autoMixChannel ? mix : null)
            : null);
          if (values) {
            setLiveChannelMix(current => current?.songKey === songKey &&
              values.every((value, index) => value?.[0] === current.values[index]?.[0] &&
                value?.[1] === current.values[index]?.[1]) ? current : { songKey, values });
          }
        }
      } catch { /* Engine may be shutting down; playback remains independent. */ }
      finally { meterPollBusy.current = false; }
    };
    void poll();
    const timer = window.setInterval(() => { void poll(); }, 50);
    return () => { active = false; window.clearInterval(timer); };
  }, [info.initialized, info.midi_loaded, desktopLayout, desktopMixerExpanded, focusView, mobileDrawer, closingDrawer, selectedMobileMixerChannel, advancedAudio, eqChannelIndex, autoMixChannel, songKey]);

  useEffect(() => {
    if (!window.GNSynthAndroid) return;
    window.__gnsynthHandleAndroidBack = () => {
      if (audioRefreshDialogRef.current?.open || fileOperationDialogRef.current?.open) return true;
      const choice = document.querySelector(".app-choice-menu.is-open");
      if (choice) {
        choice.dispatchEvent(new Event("close"));
        return true;
      }
      if (eqDialogRef.current?.open) {
        closeChannelEq();
        return true;
      }
      if (libraryBrowseDialogRef.current?.open) {
        closeMotionDialog(libraryBrowseDialogRef.current);
        return true;
      }
      if (playedSongsDialogRef.current?.open) {
        closeMotionDialog(playedSongsDialogRef.current);
        return true;
      }
      if (playlistToolsRef.current?.open) {
        closePlaylistTools();
        return true;
      }
      if (metronomeSettingsRef.current?.open) {
        metronomeSettingsRef.current.close();
        return true;
      }
      const modal = document.querySelector(".motion-dialog[open]");
      if (modal) {
        modal.dispatchEvent(new Event("cancel", { cancelable: true }));
      } else if (confirmDialog) {
        dismissConfirmation();
      } else if (queueOpen) {
        setQueueOpen(false);
      } else if (preferencesOpen) {
        setPreferencesOpen(false);
      } else if (songLibraryOpen) {
        setSongLibraryOpen(false);
        setSelectedLibrarySong(null);
      } else if (mobileDrawer) {
        setMobileDrawer(null);
      } else {
        return Boolean(closingDrawer);
      }
      return true;
    };
    return () => { delete window.__gnsynthHandleAndroidBack; };
  });

  useEffect(() => {
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node | null;
      const switchesSection = target instanceof Element &&
        (target.closest(".section-lyrics-return") || (panelsBelowNavigation && target.closest(".mobile-primary-nav")));
      if (songLibraryOpen && target && !switchesSection && !songLibraryRef.current?.contains(target)) {
        setSongLibraryOpen(false);
        setSelectedLibrarySong(null);
      }
    };
    const onEscape = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !document.querySelector("dialog[open]")) {
        if (desktopLayout) {
          cancelMixerTilePress();
          setActiveMobileDrawer(null);
        }
        setFocusView(false);
        setSongLibraryOpen(false);
        setSelectedLibrarySong(null);
        setPreferencesOpen(false);
      }
    };
    document.addEventListener("pointerdown", onPointerDown);
    document.addEventListener("keydown", onEscape);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown);
      document.removeEventListener("keydown", onEscape);
    };
  }, [cancelMixerTilePress, desktopLayout, panelsBelowNavigation, songLibraryOpen]);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const key = event.key.toLowerCase();
      if ((event.ctrlKey || event.metaKey) && key === "r") {
        event.preventDefault();
        event.stopPropagation();
        event.stopImmediatePropagation();
        return;
      }
      if (event.ctrlKey && event.code === "Space") {
        const target = event.target as HTMLElement | null;
        const typing = !!target && (target.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(target.tagName));
        if (!typing) {
          event.preventDefault();
          event.stopPropagation();
          event.stopImmediatePropagation();
          void togglePlayback();
        }
        return;
      }
      if ((event.ctrlKey || event.metaKey) && key === "p") {
        event.preventDefault(); void panicMidi();
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [lyrics.playing, busy, info.midi_loaded, channels]);

  const soloCount = useMemo(() => channels.filter(c => c.solo).length, [channels]);
  const hasSolo = momentarySolo !== null || soloCount > 0;
  const eqMainMuted = eqChannel !== null && (momentarySolo !== null
    ? momentarySolo !== eqChannel.channel
    : eqChannel.muted || (hasSolo && !eqChannel.solo));
  // The lyrics progress bar is only rendered when a lyric timeline is available.
  // Keep the value finite and bounded so malformed/empty timing data cannot
  // break the React render tree.
  const progress = Number.isFinite(lyrics.currentSeconds)
    && Number.isFinite(lyrics.totalSeconds)
    && lyrics.totalSeconds > 0
      ? Math.min(100, Math.max(0, (lyrics.currentSeconds / lyrics.totalSeconds) * 100))
      : 0;
  const chordNameAt = (cue: MidiChordCue) => transposedNote(cue.root, transpose) + cue.suffix;
  const recentChords = useMemo(() => {
    const recent: typeof chordTimeline = [];
    for (let index = chordTimeline.length - 1; index >= 0 && recent.length < 4; index--) {
      const cue = chordTimeline[index];
      if (cue.tick <= lyrics.currentTick && !cue.clear) recent.push(cue);
    }
    return recent.reverse();
  }, [chordTimeline, lyrics.currentTick]);
  const currentChord = recentChords[recentChords.length - 1];
  const keyLabel = detectedKey ? transposedNote(detectedKey.tonic, transpose) + " " + detectedKey.mode :
    (transpose === 0 ? "?" : `${transpose > 0 ? "+" : ""}${transpose} st`);
  const canTranspose = !busy && playbackProfileReady;
  useEffect(() => {
    if (!serverUrl) return;
    const controls = { tempo, transpose, keyLabel, canTranspose, canTempo: info.midi_loaded };
    void invoke("set_lan_controls", { controls }).catch(error => setMessage(String(error)));
  }, [serverUrl, tempo, transpose, keyLabel, canTranspose, info.midi_loaded]);

  const originalKey = keyTimeline[0]?.tick === 0 ? keyTimeline[0].label : null;
  const transposeStepper = <div className="key-stepper">
    <button data-icon-only type="button" aria-label="Transpose down" disabled={busy || !playbackProfileReady || transpose <= -12} onClick={() => void changeTranspose(transpose - 1)}><Icon name="minus" /></button>
    <strong title={originalKey ? "Opening key " + originalKey : "Opening key could not be detected"}>{keyLabel}</strong>
    <button data-icon-only type="button" aria-label="Transpose up" disabled={busy || !playbackProfileReady || transpose >= 12} onClick={() => void changeTranspose(transpose + 1)}><Icon name="plus" /></button>
  </div>;
  const seekMax = Math.max(0.01, lyrics.totalSeconds);
  const position = Math.min(seekPreview ?? lyrics.currentSeconds, seekMax);
  const playbackPosition = <GuardedRange aria-label="Playback position in seconds" min={0} max={seekMax} step={0.01} value={position} disabled={busy || !info.midi_loaded || lyrics.totalSeconds <= 0} onValueChange={value => void seekTo(value)} />;
  const playbackTime = <b>{formatTime(position)} / {formatTime(lyrics.totalSeconds)}</b>;
  const outputGainSlider = <GuardedRange aria-label="Output gain" min="-12" max="12" step="0.5" value={outputGainDb} disabled={!outputGainReady} onValueChange={setOutputGainDb} />;
  const masterVolumeSlider = <GuardedRange aria-label="Master volume" min="0" max="300" step="5" value={masterVolume} onValueChange={value => setMasterVolume(value)} />;
  const outputGainReadout = <b>{outputGainDb > 0 ? "+" : ""}{outputGainDb.toFixed(1)} dB</b>;
  const bottomDockSliders = <>
    <label className="system-dock-control system-dock-seek">TIME {playbackTime}{playbackPosition}</label>
    <label className="system-dock-control">MASTER <b>{masterVolume}%</b>{masterVolumeSlider}</label>
    {advancedAudio && <label className="system-dock-control"><span><span className="dock-gain-prefix">OUTPUT </span>GAIN</span>{outputGainReadout}{outputGainSlider}</label>}
  </>;
  const metronomeControl = <MetronomeControl enabled={metronomeEnabled} disabled={!info.midi_loaded || !monitorDeviceId}
    onToggle={() => setMetronomeEnabled(value => !value)} onOpenSettings={() => {
      const dialog = metronomeSettingsRef.current;
      if (dialog && !dialog.open) dialog.showModal();
    }} />;
  const librarySearching = Boolean(libraryQuery && libraryQuery !== settledSongSearch);
  const displayedLibrarySongs = libraryQuery ? matchingLibrarySongs : showSmallLibrary ? songs : recentLibrarySongs ?? [];
  const availableSongSuggestions = useMemo(() => songSuggestionsEnabled && info.midi_loaded && songSuggestions?.path === songKey
    ? songSuggestions.items.filter(({ song }) => !songQueue.includes(song.path) && !removedSongs.some(removed => removed.path === song.path))
    : [], [songSuggestionsEnabled, info.midi_loaded, songSuggestions, songKey, songQueue, removedSongs]);
  const secondsRemaining = lyrics.totalSeconds - lyrics.currentSeconds;
  // The dock's stopped state is also set when playback finishes naturally.
  const reachedSongEnd = lyrics.totalTicks > 0 && lyrics.currentTick >= lyrics.totalTicks;
  const inSuggestionWindow = lyrics.totalSeconds > 0 && Number.isFinite(secondsRemaining) && secondsRemaining <= 30 &&
    (lyrics.playing || reachedSongEnd);
  const showMainSuggestions = inSuggestionWindow && !busy && availableSongSuggestions.length > 0 &&
    !nextSong && dismissedSuggestionsFor !== songKey &&
    !startupSplashVisible && !focusView && !mobileDrawer && !songLibraryOpen && !queueOpen && !preferencesOpen;
  const mainSuggestionIndex = mainSuggestionPosition.songKey === songKey && availableSongSuggestions.length
    ? mainSuggestionPosition.index % availableSongSuggestions.length : 0;
  const mainSuggestion = availableSongSuggestions[mainSuggestionIndex];
  const hasMoreMainSuggestions = availableSongSuggestions.length > 1;
  const visibleMainSuggestion = showMainSuggestions ? mainSuggestion : undefined;
  const displayedMainSuggestion = visibleMainSuggestion ?? lastMainSuggestion?.item;
  useLayoutEffect(() => {
    if (visibleMainSuggestion) {
      setLastMainSuggestion({ item: visibleMainSuggestion, hasMore: hasMoreMainSuggestions });
    }
  }, [visibleMainSuggestion, hasMoreMainSuggestions]);
  const mainSuggestionExpanded = expandedMainSuggestion?.songKey === songKey &&
    expandedMainSuggestion.path === displayedMainSuggestion?.song.path;
  function advanceMainSuggestion() {
    setMainSuggestionPosition({ songKey, index: mainSuggestionIndex + 1 });
    setExpandedMainSuggestion(null);
  }
  useEffect(() => {
    if (!visibleMainSuggestion || !hasMoreMainSuggestions || mainSuggestionExpanded) return;
    let timer: number;
    const rotate = () => {
      const idleRemaining = 3000 - (performance.now() - mainSuggestionInteraction.current);
      if (document.hidden || mainSuggestionsRef.current?.querySelector(":focus-visible")) {
        timer = window.setTimeout(rotate, 3000);
      } else if (idleRemaining > 0) {
        timer = window.setTimeout(rotate, idleRemaining);
      } else {
        setMainSuggestionPosition({ songKey, index: mainSuggestionIndex + 1 });
        setExpandedMainSuggestion(null);
      }
    };
    timer = window.setTimeout(rotate, 3000);
    return () => window.clearTimeout(timer);
  }, [visibleMainSuggestion, hasMoreMainSuggestions, mainSuggestionExpanded, songKey, mainSuggestionIndex]);
  const libraryEmptyMessage = songs.length === 0
    ? (startupLoading ? "Loading song library…" : "No songs indexed yet. Choose your MIDI folder and scan the library.")
    : libraryQuery ? "No matching songs found."
    : (recentLibraryError ? "Could not load recently played songs." : recentLibrarySongs === null
      ? "Loading recently played songs..." : "No recently played songs.");
  const tempoStepper = <div className="tempo-stepper-buttons">
    <button data-icon-only type="button" aria-label="Decrease tempo" disabled={!info.midi_loaded} onClick={() => void changeTempo(Math.round(tempo) - 1)}><Icon name="minus" /></button>
    <input className="tempo-input" aria-label="Tempo in BPM" type="text" inputMode="numeric" maxLength={3} disabled={!info.midi_loaded} value={tempoDraft}
      onChange={event => { if (/^[0-9]{0,3}$/.test(event.currentTarget.value)) setTempoDraft(event.currentTarget.value); }}
      onBlur={commitTempoDraft} onKeyDown={event => { if (event.key === "Enter") event.currentTarget.blur(); }} />
    <button data-icon-only type="button" aria-label="Increase tempo" disabled={!info.midi_loaded} onClick={() => void changeTempo(Math.round(tempo) + 1)}><Icon name="plus" /></button>
  </div>;


  const showLibraryDownload = starterLibraryPhase === "downloading" && !lyrics.playing;
  const showUpdateDownload = !!updateDownload && !updateDownload.cancelling && !lyrics.playing;
  const showDockDownload = showUpdateDownload || showLibraryDownload;
  const libraryPercent = Math.min(100, Math.max(0, starterLibraryProgress));
  const playbackDockStatus = showDockDownload ? "status-downloading" : lyrics.playing ? "status-playing" : playbackStopped ? "status-stopped" : "status-normal";
  const dockProgress = showUpdateDownload ? updatePercent : showLibraryDownload ? libraryPercent : progress;
  return (
    <main onTouchStart={beginSectionSwipe}
      onTouchEnd={finishSectionSwipe} onTouchCancel={() => { sectionTouchRef.current = null; }}
      onClickCapture={event => {
        if (!suppressSectionSwipeClick.current || event.detail === 0) return;
        suppressSectionSwipeClick.current = false;
        event.preventDefault();
        event.stopPropagation();
      }}
      onPointerDownCapture={event => {
        if (event.pointerType !== "touch") suppressSectionSwipeClick.current = false;
      }}
      className={`app-shell${desktopLayout ? " desktop-layout" : ""}${desktopLayout && !desktopMixerExpanded ? " desktop-mixer-collapsed" : ""}${desktopLayout && !desktopMixerPresent ? " desktop-mixer-space-released" : ""}${window.GNSynthAndroid ? " android-app" : ""}${focusView ? " is-focus-view" : ""}${androidStatusBarHidden ? " android-status-bar-hidden" : ""}`}>
      {lyrics.lyricsAvailable && createPortal(
        [
          <div className="lyrics-current" key="current" style={{ order: currentLyricFirst ? 0 : 1 }}>
            <LyricWords line={lyrics.currentLine || (sectionLyricsDocked ? "" : "Get ready…")} activeWord={lyrics.currentWordIndex} />
          </div>,
          <div className="lyrics-upcoming" key="upcoming" style={{ order: currentLyricFirst ? 1 : 0 }}>{lyrics.nextLine || " "}</div>,
        ],
        currentLyricHost,
      )}
      {startupSplashVisible && <div className={`startup-splash${startupLoading ? "" : " is-exiting"}`}
        onAnimationEnd={event => {
          if (event.target === event.currentTarget && event.animationName === "splash-exit") setStartupSplashVisible(false);
        }}>
        <div className="startup-content">
          <img className="startup-brand-mark app-logo" src={logo} alt="" />
          <div className="startup-wordmark">GNSynth</div>
          <div className="startup-loader" aria-hidden="true"><span /></div>
          <div className="startup-step" role="status">{startupStep}</div>
        </div>
      </div>}
      <div className={`top-playback-dock ${playbackDockStatus}`}>
        <div className="dock-song">
          <div className="dock-song-copy"><small>NOW PLAYING</small><div className="dock-song-title-row"><NowPlayingTitle title={lyrics.songTitle || songKey.split(/[\\/]/).pop() || "NO SONG LOADED"} /><div ref={beatIndicatorRef} className={`dock-beat-indicator ${lyrics.playing ? "beat-running" : ""}`} role="img" aria-label={`Beat ${lyrics.playing ? (((lyrics.currentBeat - 1 + Math.floor((lyrics.beatElapsedSeconds + beatAdvanceMs / 1000) / Math.max(0.001, lyrics.beatDurationSeconds))) % Math.max(1, lyrics.beatsPerBar || 4)) + 1) : "idle"} of ${lyrics.beatsPerBar || 4}`} title={`MIDI beat · ${tempo} BPM · visual advance ${beatAdvanceMs} ms`}>
            {Array.from({ length: 4 }, (_, index) => {
              const beatDuration = Math.max(0.001, lyrics.beatDurationSeconds || (60 / Math.max(1, tempo)));
              const beatAdvance = lyrics.playing ? Math.floor((lyrics.beatElapsedSeconds + beatAdvanceMs / 1000) / beatDuration) : 0;
              const activeBeat = lyrics.playing ? ((lyrics.currentBeat - 1 + beatAdvance) % Math.max(1, lyrics.beatsPerBar || 4)) : -1;
              return <span key={index} className={activeBeat === index ? "beat-active" : ""}/>;
            })}
          </div></div></div>
          <button data-icon-only type="button" className="dock-utility-btn focus-view-toggle" aria-pressed={focusView} aria-label={focusView ? "Exit Focus" : "Focus View"} onClick={() => {
            if (!focusView) {
              setMobileDrawer(null);
              setSongLibraryOpen(false);
              setSelectedLibrarySong(null);
            }
            setFocusView(!focusView);
          }}><Icon name={focusView ? "minimize" : "maximize"} /></button>
          {advancedAudio && <div className="landscape-metronome">{metronomeControl}</div>}
          <button data-icon-only type="button" className="dock-utility-btn landscape-preferences" aria-label="Open Preferences" onClick={() => setPreferencesOpen(true)}><Icon name="settings" /></button>
        </div>

        <div className="lan-server-wrap">
          <button type="button" className="lan-auto-status" disabled={!serverUrl} aria-expanded={showLanQr} title={serverUrl || "Starting local network server…"} onClick={async () => {
            if (showLanQr) { setShowLanQr(false); return; }
            const address = serverUrl.match(/https?:\/\/[^\s]+/)?.[0];
            if (!address) return;
            try { const svg = await invoke<string>("generate_lan_qr", { url: address }); setLanQrSvg(svg); setShowLanQr(true); }
            catch (error) { setMessage(`Could not generate LAN QR code: ${String(error)}`); }
          }}><Icon name="qr-code" /> {serverUrl ? (serverUrl.match(/https?:\/\/[^\s]+/)?.[0] || "LAN SERVER · AUTO") : "LAN STARTING…"}</button>
          {showLanQr && lanQrSvg && <div className="lan-qr-popover"><img alt="Scan to open Pixel Synth remote control" src={`data:image/svg+xml,${encodeURIComponent(lanQrSvg)}`} /><small>SCAN TO CONNECT</small></div>}
        </div>
        <div className="top-dock-utility-controls">
          <button className="dock-utility-btn desktop-theme-toggle" onClick={() => setTheme(alternateTheme)} aria-label={`Switch to ${appThemes[alternateTheme]} theme`}><Icon name={isLightTheme ? "moon" : "sun"} /> {isLightTheme ? "DARK" : "LIGHT"}</button>
          <button className="dock-utility-btn preferences-launch-btn" onClick={() => setPreferencesOpen(true)}><Icon name="settings" /> PREFERENCES</button>
        </div>
      </div>
      <nav className="mobile-primary-nav" aria-label="Main navigation">
        <button type="button" className="mixer-nav-button" aria-label="Mixer"
          aria-expanded={desktopLayout ? desktopMixerExpanded : mobileDrawer === "mixer"} aria-controls="app-mixer"
          onClick={() => {
            if (desktopLayout) setDesktopMixerExpanded(expanded => !expanded);
            else navigateCompactSection("mixer");
          }}><Icon name="sliders-horizontal" /><span className="landscape-nav-label">Mixer</span></button>
        <div ref={songLibraryRef} className={`top-song-library ${songLibraryOpen ? "is-open" : ""}`}>
          <SongLibraryTrigger expanded={songLibraryOpen} onOpenHistory={() => setPlayedSongsOpen(true)} onToggle={() => {
            if (panelsBelowNavigation) navigateCompactSection("library");
            else setSongLibraryOpen(open => !open);
          }} />
          <div className={`top-song-menu ${songLibraryOpen ? "is-open" : "is-closed"}`} data-section-slide={sectionSlideDirection("library")} aria-hidden={!songLibraryOpen} inert={!songLibraryOpen}>
            <div className="top-library-toolbar">
              <label className="library-search-field">
                <Icon name="search" />
                <input ref={songSearchRef} className="library-search" aria-label="Search song number or title" value={songSearch} onChange={e => setSongSearch(e.target.value)} placeholder="Search" />
              </label>
              <button data-icon-only type="button" className="library-menu-close" aria-label={songSearch ? "Clear search" : "Close song library"} onClick={() => {
                setSelectedLibrarySong(null);
                if (songSearch) {
                  setSongSearch("");
                  setSettledSongSearch("");
                  songSearchRef.current?.focus();
                } else {
                  setSongLibraryOpen(false);
                }
              }}><Icon name="x" /></button>
            </div>
            {songLibraryContentVisible && <div className="library-list">
              {!libraryQuery && availableSongSuggestions.length > 0 && <>
                <h3 className="library-recent-heading">Suggested next</h3>
                {availableSongSuggestions.map(({ song, reason }) => renderLibrarySong(song, reason))}
              </>}
              {!libraryQuery && !showSmallLibrary && displayedLibrarySongs.length > 0 && <div className="library-recent-heading">Recently played</div>}
              {librarySearching ? <div className="library-empty" role="status">Searching...</div>
                : displayedLibrarySongs.length === 0 ? <div className="library-empty">{libraryEmptyMessage}</div>
                : displayedLibrarySongs.map(song => renderLibrarySong(song))}
            </div>}
          </div>
        </div>
        <button ref={queueNavRef} type="button" className="queue-nav-button" onClick={() => {
          if (panelsBelowNavigation) navigateCompactSection("queue");
          else setQueueOpen(true);
        }} aria-label={songQueue.length ? `Queue, ${songQueue.length} ${songQueue.length === 1 ? "song" : "songs"}` : "Queue"} aria-expanded={queueOpen} aria-controls="song-queue">
          <span className="collection-nav-pulse" aria-hidden="true" />
          <Icon name="list-ordered" />
          {songQueue.length > 0 && <span className="queue-count-banner" aria-hidden="true">{songQueue.length}</span>}
          <span className="landscape-nav-label">Queue</span>
        </button>
        {!desktopLayout && <button ref={playlistNavRef} type="button" className="playlist-nav-button"
          onClick={() => navigateCompactSection("playlist")} aria-label="Playlist" aria-expanded={mobileDrawer === "playlist"} aria-controls="app-playlist">
          <span className="collection-nav-pulse" aria-hidden="true" />
          <Icon name="list-music" /><span className="landscape-nav-label">Playlist</span>
        </button>}
        <button data-icon-only type="button" className="mobile-more-controls" aria-label="More controls" aria-expanded={mobileDrawer === "controls"} aria-controls="player-controls-panel" onClick={() => {
          if (panelsBelowNavigation) navigateCompactSection("controls");
          else {
            setSongLibraryOpen(false);
            setMobileDrawer(mobileDrawer === "controls" ? null : "controls");
          }
        }}><Icon name="ellipsis" /></button>
      </nav>






      {(preferencesOpen || preferencesPrepared) && <div className={`preferences-overlay ${preferencesOpen ? "is-open" : "is-closed"}`} inert={!preferencesOpen || confirmDialog !== null} role="presentation" onMouseDown={e => { if (e.target === e.currentTarget) setPreferencesOpen(false); }}>
        <Activity mode={preferencesContentVisible ? "visible" : "hidden"}>
        <section className="preferences-window" role="dialog" aria-modal="true" aria-labelledby="preferences-title">
          <header className="preferences-header">
            <div className="preferences-heading"><img className="preferences-app-icon app-logo" src={logo} alt="GNSynth" /><div><h2 id="preferences-title">Preferences</h2></div></div>
            <button data-icon-only className="preferences-close" onClick={() => setPreferencesOpen(false)} aria-label="Close preferences"><Icon name="x" /></button>
          </header>
          <div className="preferences-body">
            <button type="button" className="preferences-mobile-menu-toggle" aria-expanded={preferencesMenuOpen} aria-controls="preferences-section-menu" onClick={() => setPreferencesMenuOpen(open => !open)}><Icon name="menu" /> {preferenceSections[preferencesTab]}<Icon className="preferences-menu-chevron" name={preferencesMenuOpen ? "chevron-up" : "chevron-down"} /></button>
            <nav id="preferences-section-menu" className={`preferences-sidebar${preferencesMenuOpen ? " is-mobile-open" : ""}`} aria-label="Preference sections">
              <button type="button" aria-current={preferencesTab === "general" ? "page" : undefined} className={preferencesTab === "general" ? "active" : ""} onClick={() => openPreferencesTab("general")}><Icon name="settings" /> General</button>
              <button type="button" aria-current={preferencesTab === "audio" ? "page" : undefined} className={preferencesTab === "audio" ? "active" : ""} onClick={() => openPreferencesTab("audio")}><Icon name="headphones" /> Audio Outputs {advancedAudio && <small>{audioDevices.length}</small>}</button>
              <button type="button" aria-current={preferencesTab === "midi" ? "page" : undefined} className={preferencesTab === "midi" ? "active" : ""} onClick={() => openPreferencesTab("midi")}><Icon name="music" /> MIDI Outputs</button>
              <button type="button" aria-current={preferencesTab === "library" ? "page" : undefined} className={preferencesTab === "library" ? "active" : ""} onClick={() => openPreferencesTab("library")}><Icon name="music" /> MIDI Library <small>{songs.length}</small></button>
              <button type="button" aria-current={preferencesTab === "soundfonts" ? "page" : undefined} className={preferencesTab === "soundfonts" ? "active" : ""} onClick={() => openPreferencesTab("soundfonts")}><Icon name="audio-lines" /> SoundFont Library <small>{soundfonts.length}</small></button>
              <button type="button" aria-current={preferencesTab === "profiles" ? "page" : undefined} className={preferencesTab === "profiles" ? "active" : ""} onClick={() => openPreferencesTab("profiles")}><Icon name="users" /> Profiles <small>{profiles.length}</small></button>
              <button type="button" aria-current={preferencesTab === "security" ? "page" : undefined} className={preferencesTab === "security" ? "active" : ""} onClick={() => openPreferencesTab("security")}><Icon name="lock" /> Web Security</button>
              <button type="button" aria-current={preferencesTab === "backup" ? "page" : undefined} className={preferencesTab === "backup" ? "active" : ""} onClick={() => openPreferencesTab("backup")}><Icon name="download" /> Backup & Import</button>
            </nav>
            <div className="preferences-content">
              {visitedPreferencesTabs.includes("general") && <Activity mode={preferencesTab === "general" ? "visible" : "hidden"}><div className="preferences-panel">
                <div className="preferences-general-settings">
                  <UsernameSettings key={userName} name={userName} onSave={saveUserName} />
                  <label><span><strong>Display DPI</strong><small>Scales the app interface.</small></span><AppSelect aria-label="Display DPI" value={displayDpi} onChange={value => setDisplayDpi(Number(value))}>
                    {displayDpiOptions.map(dpi => <option key={dpi} value={dpi}>{dpi} DPI ({Math.round(dpi / 96 * 100)}%)</option>)}
                  </AppSelect></label>
                  {window.GNSynthAndroid?.setRefreshRateMode && <label>
                    <span><strong>Refresh rate</strong><small>{supportsHighRefreshRate ? "Sets the preferred refresh rate for GNSynth." : "This screen doesn’t support High."}</small></span>
                    <AppSelect aria-label="Refresh rate" value={effectiveRefreshRate} disabled={!supportsHighRefreshRate} onChange={value => {
                      if (value !== "low" && value !== "high") return;
                      setRefreshRateMode(value);
                      localStorage.setItem("gnsynth-refresh-rate", value);
                    }}>
                      <option value="low">Low</option>
                      <option value="high">High</option>
                    </AppSelect>
                  </label>}
                  <label><strong>Font Chooser</strong><AppSelect aria-label="Font Chooser" value={appFont} onChange={value => setAppFont(value as keyof typeof appFonts)}>
                    {Object.keys(appFonts).map(font => <option key={font}>{font}</option>)}
                  </AppSelect></label>
                  <label><strong>Theme</strong><AppSelect aria-label="Theme" value={theme} onChange={value => {
                                    if (isAppTheme(value)) setTheme(value);
                  }}>
                    {Object.entries(appThemes).map(([value, label]) => <option key={value} value={value}>{label}</option>)}
                  </AppSelect></label>
                  <label><strong>Toast Notifications</strong><input type="checkbox" role="switch" checked={toastEnabled} onChange={event => {
                    const enabled = event.currentTarget.checked;
                    setToastEnabled(enabled);
                    setToastMessages([]);
                    localStorage.setItem("pixel-synth-toast-enabled", String(enabled));
                  }} /></label>
                  <label><span><strong>Song Suggestions</strong><small>Show similar songs in Song Library.</small></span>
                    <input type="checkbox" role="switch" aria-label="Song Suggestions" checked={songSuggestionsEnabled} onChange={event => {
                      const enabled = event.currentTarget.checked;
                      setSongSuggestionsEnabled(enabled);
                      localStorage.setItem("gnsynth-song-suggestions", String(enabled));
                    }} />
                  </label>
                  <label><span><strong>Full Screen</strong></span><input type="checkbox" role="switch" aria-label="Full Screen" checked={window.GNSynthAndroid ? androidStatusBarHidden : isFullscreen} onChange={() => void toggleFullscreen()} /></label>
                  {floatingLyricsAvailable && <label>
                    <span><strong>Floating lyrics when minimized</strong><small>Show the current and next lyric lines while a song is playing.</small></span>
                    <input type="checkbox" role="switch" checked={floatingLyricsEnabled} onChange={event => {
                      const enabled = event.currentTarget.checked;
                      window.GNSynthAndroid?.setFloatingLyricsEnabled?.(enabled);
                      setFloatingLyricsEnabled(enabled);
                    }} />
                  </label>}
                  <label><span><strong>Smooth Stop</strong><small>Fades active playback before stopping or changing songs.</small></span>
                    <input type="checkbox" role="switch" checked={smoothStopEnabled} onChange={event => {
                      const enabled = event.currentTarget.checked;
                      setSmoothStopEnabled(enabled);
                      localStorage.setItem(smoothStopEnabledKey, String(enabled));
                    }} />
                  </label>
                  <label><span><strong>Fade duration</strong><small>{smoothStopDuration} ms</small></span>
                    <GuardedRange className="smooth-stop-duration" aria-label="Smooth Stop fade duration in milliseconds"
                      min={0} max={maxSmoothStopMs} step={50} value={smoothStopDuration} disabled={!smoothStopEnabled}
                      onValueChange={value => {
                        setSmoothStopDuration(value);
                        localStorage.setItem(smoothStopDurationKey, String(value));
                      }} />
                  </label>
                  {alphaDiagnosticsAvailable && <label>
                    <span><strong>Share startup diagnostics</strong><small>{alphaDiagnosticsDetails}</small></span>
                    <input type="checkbox" role="switch" aria-label="Share startup diagnostics" checked={alphaDiagnosticsEnabled}
                      onChange={event => chooseAlphaDiagnostics(event.currentTarget.checked)} />
                  </label>}
                </div>
                {window.GNSynthAndroid && <section className="app-updates-card" aria-labelledby="app-updates-title">
                  <Icon name="download" className="app-updates-icon" />
                  <div className="app-updates-details">
                    <h4 id="app-updates-title">App updates</h4>
                    {installedVersion && <span>Installed version {installedVersion}</span>}
                    {updateStatus && <p role="status">{updateStatus}</p>}
                  </div>
                  <div className="app-updates-actions">
                    <button type="button" className="btn" disabled={updating}
                      onClick={() => void installUpdate()}>Check for updates</button>
                    {availableUpdate && <button type="button" className="btn btn-primary"
                      disabled={updating} onClick={() => void installUpdate(availableUpdate)}>Install update</button>}
                  </div>
                  {preferencesOpen && preferencesTab === "general" && updateDownloadControls}
                </section>}
              </div></Activity>}
              {visitedPreferencesTabs.includes("library") && <Activity mode={preferencesTab === "library" ? "visible" : "hidden"}><div className="preferences-panel">
                {libraryStartupError && <p role="alert">{libraryStartupError}</p>}
                <section className="preferences-setting-card preferences-library-browser">
                  <div><strong>MIDI collection</strong><p>{songs.length.toLocaleString()} indexed {songs.length === 1 ? "song" : "songs"}</p></div>
                  <button type="button" className="btn" aria-haspopup="dialog" onClick={() => setLibraryBrowseOpen(true)}>
                    <Icon name="music" /> Browse MIDI library
                  </button>
                </section>
                {window.GNSynthAndroid && starterLibraryInstalled !== null && <section className="preferences-setting-card" aria-labelledby="starter-library-title">
                  <div>
                    <strong id="starter-library-title">Starter MIDI Library</strong>
                    {starterLibraryPhase === "downloading" && <>
                      <progress aria-label="Starter library download" max={100} value={starterLibraryProgress} />
                      <p>{starterLibraryProgress}% downloaded</p>
                    </>}
                    <p role="status">
                      {starterLibraryPhase === "indexing" ? "Indexing the starter library…" :
                        starterLibraryPhase === "cancelling" ? "Pausing download…" :
                        starterLibraryPhase === "downloading" ? "" :
                        starterLibraryProgress >= 0
                          ? `${starterLibraryProgress}% saved. ${starterLibraryStatus}`
                          : starterLibraryStatus || (starterLibraryInstalled ? "Installed" : "504 MB download")}
                    </p>
                  </div>
                  {starterLibraryPhase === "idle" && (starterLibraryProgress >= 0
                    ? <button type="button" className="btn btn-primary" onClick={() => void downloadStarterLibrary()}>Resume download</button>
                    : starterLibraryInstalled
                    ? <button type="button" className="btn" onClick={() => askForConfirmation(
                      "Redownload starter library?", "This downloads a fresh 504 MB copy and restores starter songs removed from the library.",
                      downloadStarterLibrary, "REDOWNLOAD",
                    )}>Redownload Starter Library</button>
                    : <button type="button" className="btn btn-primary" onClick={() => void downloadStarterLibrary()}>Download Starter Library</button>)}
                  {starterLibraryPhase === "downloading" && <button type="button" className="btn" onClick={() => {
                    setStarterLibraryPhase("cancelling");
                    window.GNSynthAndroid?.cancelStarterLibraryDownload();
                  }}>Pause download</button>}
                </section>}
                {window.GNSynthAndroid && <div className="preferences-setting-card">
                  <div><strong>Shared MIDI folder</strong><p>Internal storage / GNSynth / Midi Files</p>
                    {sharedMidiStatus && <p role="status">{sharedMidiStatus}</p>}
                  </div>
                  <div className="midi-library-preferences-actions">
                    {sharedMidiFolder && <button type="button" className="btn" disabled={busy || sharedMidiBusy}
                      onClick={() => void refreshSharedMidiFolder(true)}><Icon name="plus" /> Add MIDI files</button>}
                    <button type="button" className="btn" disabled={busy || sharedMidiBusy} onClick={() => void refreshSharedMidiFolder()}>
                      <Icon name={sharedMidiFolder ? "scan" : "folder-open"} />
                      {sharedMidiBusy ? "Working…" : sharedMidiFolder ? "Scan shared folder" : "Allow storage access"}
                    </button>
                  </div>
                </div>}
                <div className="midi-library-preferences">
                  <label className="audio-device-field"><span>MIDI LIBRARY FOLDER</span><input readOnly value={libraryFolder} placeholder="Choose MIDI library folder"/></label>
                  <div className="midi-library-preferences-actions">
                    <button className="btn" disabled={busy} onClick={() => void pickLibrarySource(false)}><Icon name="folder-open" /> BROWSE FOLDER</button>
                    <button className="btn" disabled={busy} onClick={() => void pickLibrarySource(true)}><Icon name="file-archive" /> CHOOSE ZIP</button>
                    <button className="btn btn-primary" disabled={busy || !libraryFolder.trim()} onClick={() => void scanLibrary()}><Icon name="scan" /> SCAN LIBRARY</button>
                  </div>

                </div>
              </div></Activity>}
              {visitedPreferencesTabs.includes("profiles") && <Activity mode={preferencesTab === "profiles" ? "visible" : "hidden"}><div className="preferences-panel">
                
            <div className="top-profile-content">
<div className="profile-menu-heading"><strong>PROFILE MANAGER</strong><small>Song mixer · SoundFonts · Playlists</small></div>
            {profiles.map(profile => <div className={`profile-entry ${profile.active ? "profile-entry-active" : ""}`} key={profile.id}>
              <button type="button" className="profile-switch-btn" disabled={busy || profile.active || lyrics.playing} onClick={() => void switchProfile(profile)}><Icon name={profile.active ? "circle-check" : "circle"} /><span>{profile.name}</span></button>
              <button className="btn btn-small" onClick={() => void exportProfile(profile)}><Icon name="download" /> EXPORT</button>
              <button data-icon-only className="btn btn-small" aria-label="Rename profile" onClick={() => void renameProfile(profile)}><Icon name="pencil" /></button>
              <button data-icon-only className="btn btn-small btn-danger" aria-label="Delete profile" disabled={profile.active || profiles.length <= 1} onClick={() => void deleteProfile(profile)}><Icon name="x" /></button>
            </div>)}
            <div className="profile-menu-actions">
              <button className="btn btn-primary" disabled={busy} onClick={() => void createProfile()}><Icon name="plus" /> NEW PROFILE</button>
              <button className="btn" disabled={busy} onClick={() => void importProfile()}><Icon name="upload" /> IMPORT .PXPROFILE</button>
            </div>
            <small className="profile-menu-note">Exports include the actual SF2 files, mixer states, channel assignments, percussion modes, playback settings and playlists. MIDI library and audio-device preferences remain shared.</small>
</div>
          
              </div></Activity>}
              {visitedPreferencesTabs.includes("soundfonts") && <Activity mode={preferencesTab === "soundfonts" ? "visible" : "hidden"}><div className="preferences-panel soundfont-library">
                  <label className="soundfont-percussion-field">
                    <span><strong>Default Percussion SoundFont</strong><small>Channel 10 and channel 11 when detected as percussion.</small></span>
                    <AppSelect aria-label="Default Percussion SoundFont" value={percussionSoundfontPath ?? ""} disabled={busy} onChange={value => void choosePercussionSoundfont(value || null)}>
                      <option value="">Follow library priority</option>
                      {percussionSoundfontPath && !percussionSoundfont && <option value={percussionSoundfontPath} disabled>{percussionSoundfontPath.split(/[\\/]/).pop()} unavailable</option>}
                      {enabledSoundfonts.map(sf => <option key={sf.path} value={sf.path}>{sf.path.split(/[\\/]/).pop()}</option>)}
                    </AppSelect>
                  </label>
                <div className="soundfont-add">
                  <div className="file-picker-row">
                    <input readOnly value={soundfont} title={soundfont} aria-label="Selected SoundFont file" placeholder="Choose a SoundFont file…" />
                    <button type="button" className="btn" disabled={busy || !info.initialized} onClick={() => void pickSoundFont()}><Icon name="folder-open" /> Browse</button>
                  </div>
                </div>
                <div className="soundfont-library-list">
                  {soundfonts.length === 0 && <small>No SoundFonts in the library.</small>}
                  {soundfonts.map((sf, index) => {
                    const filename = sf.path.split(/[\\/]/).pop() || sf.path;
                    const enabled = sf.id !== null;
                    return <div className="soundfont-library-entry" key={sf.path}>
                      <div className="soundfont-library-name">
                        <strong title={filename}>{filename}</strong>
                        <small>Priority {sf.priority}</small>
                      </div>
                      <div className="soundfont-row-actions">
                        <button type="button" role="switch" aria-checked={enabled} aria-label={filename} className="btn btn-small soundfont-enable" disabled={busy || !info.initialized} onClick={() => void toggleSoundfont(sf)}>{enabled ? "On" : "Off"}</button>
                        <button data-icon-only type="button" className="btn btn-small" aria-label={`Increase priority for ${filename}`} disabled={busy || index === 0} onClick={() => void moveSoundfont(index, -1)}><Icon name="arrow-up" /></button>
                        <button data-icon-only type="button" className="btn btn-small" aria-label={`Decrease priority for ${filename}`} disabled={busy || index === soundfonts.length - 1} onClick={() => void moveSoundfont(index, 1)}><Icon name="arrow-down" /></button>
                        <button data-icon-only type="button" className="btn btn-small btn-danger" aria-label={`Delete ${filename}`} disabled={busy} onClick={() => void deleteSoundfont(sf.path)}><Icon name="trash-2" /></button>
                      </div>
                    </div>;
                  })}
                </div>
                <div className="soundfont-reset-row">
                  <button type="button" className="btn btn-small btn-danger" disabled={busy} onClick={() => void resetAllSongSoundfontAssignments()}>Reset all song assignments</button>
                  <small>Reassigns saved song channels to the highest-priority loaded SoundFont.</small>
                </div>
              </div></Activity>}
              {visitedPreferencesTabs.includes("audio") && <Activity mode={preferencesTab === "audio" ? "visible" : "hidden"}><div className="preferences-panel">
                
        <div className="top-audio-menu">
          <label className="audio-device-field">
            <span>Audio output mode</span>
            <AppSelect aria-label="Audio output mode" value={audioOutputMode} disabled={startupLoading || busy || audioDeviceApplying} onChange={value => void chooseAudioOutputMode(value === "advanced" ? "advanced" : "automatic")}>
              <option value="automatic">Automatic</option>
              <option value="advanced">Advanced</option>
            </AppSelect>
          </label>

{advancedAudio && <>
<div className="audio-routing-grid">
          <label className="audio-device-field"><span>MAIN OUTPUT · SPEAKERS</span><AppSelect aria-label="Main output speakers" value={mainDeviceId} disabled={audioDeviceApplying} onChange={value => chooseMainDevice(value)}><option value="">Not selected</option>{mainDeviceId && !audioDevices.some(device => device.id === mainDeviceId) && <option value={mainDeviceId} disabled>Saved output unavailable</option>}{audioDevices.map(device => <option key={device.id} value={device.id}>{device.name}{device.isDefault ? " · DEFAULT" : ""}</option>)}</AppSelect></label>
          <label className="audio-device-field"><span>MONITOR OUTPUT · HEADPHONES</span><AppSelect aria-label="Monitor output headphones" value={monitorDeviceId} disabled={audioDeviceApplying} onChange={value => chooseMonitorDevice(value)}><option value="">Not selected</option>{monitorDeviceId && !audioDevices.some(device => device.id === monitorDeviceId) && <option value={monitorDeviceId} disabled>Saved output unavailable</option>}{audioDevices.map(device => <option key={device.id} value={device.id}>{device.name}{device.isDefault ? " · DEFAULT" : ""}</option>)}</AppSelect></label>
          <button className="btn" disabled={audioDeviceApplying} onClick={() => void refreshAudioDevicesFromPreferences()}><Icon name="refresh-cw" /> {audioDeviceApplying ? "APPLYING…" : "REFRESH DEVICES"}</button>
        </div>
        <div className="audio-device-note">{!info.initialized ? "Audio engine is offline or starting. Device selections are saved and will be used when the engine starts." : audioDeviceApplying ? "Applying audio device change…" : !mainDeviceId ? "Main output is not selected, so the Main mix is silent. The internal render clock stays active so Monitor output can still play." : monitorDeviceId && monitorDeviceId === mainDeviceId ? "Main and Monitor share this device. Both independent mixes are routed to the same output; Monitor Send and Main mute controls remain separate." : monitorDeviceId ? "Dual output is active. Main plays the full mix; Monitor plays channels with MON SEND above 0%, even when those channels are muted on Main." : "Select a Monitor endpoint to enable the Monitor mix. Monitor follows each channel's MON SEND and remains independent of Main mute."} {info.initialized ? "Device changes apply immediately while audio is running." : ""}</div>
        </>}
        <div className="preferences-setting-card audio-engine-preference"><div><strong>Audio Engine</strong><small className="engine-preference-status"><span className={info.initialized && !engineError ? "status-dot on" : "status-dot"}/>{engineError ? "Engine issue" : info.initialized ? "Engine ready" : "Engine offline"}</small></div><button className="btn btn-primary" disabled={busy || audioDeviceApplying} onClick={() => void (info.initialized ? resetAudioEngine() : startAudioEngine())}>{busy ? (info.initialized ? "RESETTING…" : "STARTING…") : (info.initialized ? "RESET ENGINE" : "START / RETRY")}</button></div>
        <div className="beat-sync-panel">
          <div className="output-sync-heading"><strong>BEAT INDICATOR TIMING</strong><span>{beatAdvanceMs} ms advance</span></div>
          <label className="output-delay-control"><span><b>VISUAL BEAT ADVANCE</b><strong>{beatAdvanceMs} ms</strong></span><GuardedRange min="0" max="250" step="1" value={beatAdvanceMs} onValueChange={value => setBeatAdvanceMs(value)} /><small>Moves the visual beat ahead to compensate for display or polling delay. Does not alter audio playback.</small></label>
        </div>
        {advancedAudio && <div className="output-sync-panel">
          <div className="output-sync-heading"><strong>OUTPUT SYNCHRONIZATION</strong><span>0–1000 ms · 1 ms steps</span></div>
          <div className="output-sync-controls">
            <div className="output-delay-control"><span><b>MAIN OUTPUT DELAY</b><strong>{mainOutputDelayMs} ms</strong></span><div className="output-delay-slider-row"><button data-icon-only type="button" className="output-delay-step" aria-label="Decrease Main output delay by 1 millisecond" disabled={!outputDelaysReady || mainOutputDelayMs <= 0} onClick={() => setMainOutputDelayMs(value => Math.max(0, value - 1))}><Icon name="minus" /></button><GuardedRange aria-label="Main output delay" min="0" max="1000" step="1" value={mainOutputDelayMs} disabled={!outputDelaysReady} onValueChange={value => setMainOutputDelayMs(value)} /><button data-icon-only type="button" className="output-delay-step" aria-label="Increase Main output delay by 1 millisecond" disabled={!outputDelaysReady || mainOutputDelayMs >= 1000} onClick={() => setMainOutputDelayMs(value => Math.min(1000, value + 1))}><Icon name="plus" /></button></div><small>Use when Main needs additional delay.</small></div>
            <div className="output-delay-control"><span><b>MONITOR OUTPUT DELAY</b><strong>{monitorOutputDelayMs} ms</strong></span><div className="output-delay-slider-row"><button data-icon-only type="button" className="output-delay-step" aria-label="Decrease Monitor output delay by 1 millisecond" disabled={!outputDelaysReady || monitorOutputDelayMs <= 0} onClick={() => setMonitorOutputDelayMs(value => Math.max(0, value - 1))}><Icon name="minus" /></button><GuardedRange aria-label="Monitor output delay" min="0" max="1000" step="1" value={monitorOutputDelayMs} disabled={!outputDelaysReady} onValueChange={value => setMonitorOutputDelayMs(value)} /><button data-icon-only type="button" className="output-delay-step" aria-label="Increase Monitor output delay by 1 millisecond" disabled={!outputDelaysReady || monitorOutputDelayMs >= 1000} onClick={() => setMonitorOutputDelayMs(value => Math.min(1000, value + 1))}><Icon name="plus" /></button></div><small>Use when Monitor needs additional delay.</small></div>
          </div>
          <div className="audio-device-note">For Bluetooth Main + wired headphones, increase the delay on whichever output arrives first until both are aligned. Changes crossfade smoothly while playback continues. Delay settings are saved globally and per song.</div>
        </div>}
        {engineError && <div className="audio-device-error">{engineError}</div>}
        {audioDeviceError && <div className="audio-device-error">Audio device issue: {audioDeviceError}</div>}
</div>
      
              </div></Activity>}
              {visitedPreferencesTabs.includes("midi") && <Activity mode={preferencesTab === "midi" ? "visible" : "hidden"}><div className="preferences-panel">
                <section className="preferences-setting-card midi-output-card" aria-labelledby="midi-output-level-title">
                  <div className="midi-output-card-header">
                    <div><strong id="midi-output-level-title">MIDI Output Level</strong></div>
                    <label className="midi-output-switch">
                      <input type="checkbox" role="switch" aria-labelledby="midi-output-level-title" checked={midiOutputLevel ?? false}
                        disabled={midiOutputLevel === null || midiOutputLevelBusy}
                        onChange={event => void updateMidiOutputLevel(event.currentTarget.checked)} />
                      <span aria-hidden="true">{midiOutputLevel ? "On" : "Off"}</span>
                    </label>
                  </div>
                  {midiOutputLevelError && <p role="alert">{midiOutputLevelError}</p>}
                </section>
                <section className="preferences-setting-card midi-output-card" aria-labelledby="force-midi-out-title">
                  <div className="midi-output-card-header">
                    <div><strong id="force-midi-out-title">Force MIDI Out</strong></div>
                    <label className="midi-output-switch">
                      <input type="checkbox" role="switch" aria-labelledby="force-midi-out-title" checked={forceMidiOut?.enabled ?? false}
                        disabled={!forceMidiOut || forceMidiOutBusy}
                        onChange={event => void updateForceMidiOut({ enabled: event.currentTarget.checked })} />
                      <span aria-hidden="true">{forceMidiOut?.enabled ? "On" : "Off"}</span>
                    </label>
                  </div>
                  {forceMidiOut && <div className="force-midi-output-ports">
                    {(["bassOutput", "percussionOutput"] as const).map(key => <label key={key}>
                      <span>{key === "bassOutput" ? "Bass MIDI output" : "Percussion MIDI output"}</span>
                      <AppSelect aria-label={key === "bassOutput" ? "Bass MIDI output" : "Percussion MIDI output"} value={forceMidiOut[key]} disabled={forceMidiOutBusy} onChange={value => void updateForceMidiOut({ [key]: value })}>
                        <option value="">Internal (FluidSynth)</option>
                        {forceMidiOut[key] && !midiOutputDevices.some(device => device.id === forceMidiOut[key]) &&
                          <option value={forceMidiOut[key]} disabled>Saved port unavailable</option>}
                        {midiOutputDevices.map(device => <option key={device.id} value={device.id}>{device.name}</option>)}
                      </AppSelect>
                    </label>)}
                  </div>}
                  {forceMidiOutError && <p role="alert">{forceMidiOutError}</p>}
                </section>
                {window.GNSynthAndroid && <section className="preferences-setting-card midi-output-card" aria-labelledby="virtual-midi-title">
                  <div className="midi-output-card-header">
                    <div><strong id="virtual-midi-title">Virtual MIDI Out</strong></div>
                    <label className="midi-output-switch">
                      <input type="checkbox" role="switch" aria-labelledby="virtual-midi-title" checked={virtualMidiEnabled === true} disabled={virtualMidiBusy || virtualMidiEnabled === null} onChange={event => void updateVirtualMidi(event.currentTarget.checked)} />
                      <span aria-hidden="true">{virtualMidiEnabled ? "On" : "Off"}</span>
                    </label>
                  </div>
                  {virtualMidiEnabled && <>
                    <p>Select the same GNSynth MIDI OUT port in the mixer and as the MIDI source in the receiving app.</p>
                    <div className="midi-output-actions">
                      <button type="button" className="btn" disabled={virtualMidiBusy} onClick={() => void testVirtualMidi()}>
                        <Icon name="music" /> Test port 1
                      </button>
                    </div>
                  </>}
                  {virtualMidiMessage && <p role="status">{virtualMidiMessage}</p>}
                </section>}
                <div className="wifi-midi-heading">
                  <strong>Wi-Fi MIDI</strong>
                  <button type="button" className="btn midi-bridge-download-button" onClick={() => openPreferencesTab("security")}>
                    <Icon name="download" /> Get GN MIDI Bridge
                  </button>
                </div>
                {wifiMidiError && <p role="status">{wifiMidiError}</p>}
                {wifiMidiOutputs.map(output => <WifiMidiOutput key={output.id} saved={output}
                  available={midiOutputDevices.some(device => device.id === output.id)}
                  onToast={showToast}
                  onSave={async settings => {
                    setWifiMidiOutputs(outputs => outputs.map(output => output.id === settings.id ? settings : output));
                    setMidiOutputDevices(await invoke<MidiOutputDevice[]>("list_midi_output_devices"));
                  }} />)}
                <section className="preferences-setting-card midi-output-card" aria-labelledby="midi-ports-title">
                  <div className="midi-output-card-header">
                    <div><strong id="midi-ports-title">Available MIDI ports</strong><p role="status" className={midiOutputDevices.length ? "midi-port-available" : undefined}>{midiOutputDevices.length ? midiOutputDevices.map(device => device.name).join(" · ") : "No external ports available."}</p></div>
                    <button type="button" className="btn" disabled={midiOutputLoading} onClick={() => void refreshMidiOutputDevices()}><Icon name="refresh-cw" /> {midiOutputLoading ? "Scanning…" : "Refresh ports"}</button>
                  </div>
                  <div className="output-delay-control">
                    <span><b>MIDI OUT TIMING TRIM</b><strong>{midiTimingTrimMs > 0 ? "+" : ""}{midiTimingTrimMs} ms</strong></span>
                    <div className="output-delay-slider-row">
                      <button data-icon-only type="button" className="output-delay-step" aria-label="Decrease MIDI Out timing trim by 5 milliseconds"
                        disabled={!midiTimingReady || midiTimingTrimMs <= MIDI_TIMING_TRIM_MIN}
                        onClick={() => void changeMidiTimingTrim(Math.max(MIDI_TIMING_TRIM_MIN, midiTimingTrimMs - MIDI_TIMING_TRIM_BUTTON_STEP))}>
                        <Icon name="minus" />
                      </button>
                      <GuardedRange aria-label="MIDI Out timing trim" min={MIDI_TIMING_TRIM_MIN} max={MIDI_TIMING_TRIM_MAX} step={1}
                        value={midiTimingTrimMs} disabled={!midiTimingReady} onValueChange={value => void changeMidiTimingTrim(value)} />
                      <button data-icon-only type="button" className="output-delay-step" aria-label="Increase MIDI Out timing trim by 5 milliseconds"
                        disabled={!midiTimingReady || midiTimingTrimMs >= MIDI_TIMING_TRIM_MAX}
                        onClick={() => void changeMidiTimingTrim(Math.min(MIDI_TIMING_TRIM_MAX, midiTimingTrimMs + MIDI_TIMING_TRIM_BUTTON_STEP))}>
                        <Icon name="plus" />
                      </button>
                    </div>
                    <small>{midiAudioLatencyMs > 0 ? `Estimated audio latency ${midiAudioLatencyMs} ms. ` : ""}Increase the trim if MIDI still sounds early.</small>
                  </div>
                </section>
              </div></Activity>}
              {visitedPreferencesTabs.includes("security") && <Activity mode={preferencesTab === "security" ? "visible" : "hidden"}><div className="preferences-panel">
                <div className="preferences-setting-card"><strong>Lyrics and Control Remote</strong>
                  <button type="button" className="btn" disabled={!lanAddress || preferencesQrPending} aria-haspopup="dialog"
                    onClick={() => { if (lanAddress) void openPreferencesQr("Lyrics and Control Remote", lanAddress); }}>
                    <Icon name="qr-code" /> Show QR
                  </button>
                </div>
                <section className="preferences-setting-card midi-bridge-downloads" aria-labelledby="midi-bridge-downloads-title">
                  <strong id="midi-bridge-downloads-title">GN MIDI Bridge Downloads</strong>
                  {[
                    { platform: "Android", fileType: "APK", url: midiBridgeDownloadUrl },
                    { platform: "Windows", fileType: "EXE", url: midiBridgeWindowsUrl },
                  ].map(({ platform, fileType, url }) => {
                    return <div className="midi-bridge-download-row" key={platform}>
                      <div className="midi-bridge-platform">
                        <Icon name={platform === "Android" ? "android" : "windows"} />
                        <strong>{platform}</strong>
                        <span>{fileType}</span>
                      </div>
                      <div className="midi-bridge-download-controls">
                        <button type="button" className="btn" disabled={!url || preferencesQrPending} aria-haspopup="dialog"
                          aria-label={`Show ${platform} download QR code`} onClick={() => { if (url) void openPreferencesQr(`GN MIDI Bridge for ${platform}`, url); }}>
                          <Icon name="qr-code" /> Show QR
                        </button>
                      </div>
                    </div>;
                  })}
                </section>
                <div className="preferences-setting-card"><div><strong>LAN Web Control Password</strong></div><button className="btn btn-primary" onClick={async () => { const password = window.prompt("Enter a new web control password (4–128 characters):"); if (password === null) return; try { setMessage(await invoke<string>("change_web_password", { newPassword: password })); } catch (error) { setMessage(`Password change failed: ${String(error)}`); } }}><Icon name="lock" /> CHANGE PASSWORD</button></div>
                <div className="preferences-setting-card">
                  <div><strong>Web Control Sessions</strong><p>Sign out all browsers and cancel pending access requests. The password stays the same.</p></div>
                  <button type="button" className="btn btn-danger" onClick={() => askForConfirmation(
                    "Deauthorize all connections?",
                    "Every browser will need to sign in again or request approval. Playback will continue.",
                    async () => {
                      await invoke("deauthorize_all_web");
                      showToast("All web connections deauthorized.");
                    },
                    "DEAUTHORIZE ALL"
                  )}><Icon name="lock" /> DEAUTHORIZE ALL CONNECTIONS</button>
                </div>

              </div></Activity>}
              {visitedPreferencesTabs.includes("backup") && <Activity mode={preferencesTab === "backup" ? "visible" : "hidden"}><div className="preferences-panel">
                <div className="preferences-setting-card"><div><strong>All Songs Backup · .GN</strong></div><button type="button" className="btn btn-primary" disabled={busy} onClick={() => void backupAllSongStates()}><Icon name="download" /> BACKUP ALL .GN</button></div>
                <div className="preferences-setting-card"><div><strong>Import All Songs · .GN</strong></div><button type="button" className="btn" disabled={busy} onClick={() => void importAllSongStates()}><Icon name="upload" /> IMPORT ALL .GN</button></div>
                <div className="preferences-info-note">Profile backups (.pxprofile) are managed in the Profiles section and include the profile's actual SoundFont files. The .gn backup is for song settings across the library.</div>
              </div></Activity>}
            </div>
          </div>
          <footer className="preferences-footer">
            <div className="preferences-footer-actions">
              <button type="button" className="btn preferences-test-tone" data-icon-only aria-label="Test tone" title="Test tone" disabled={!info.initialized} onClick={() => void invoke<string>("play_output_sync_test").then(setMessage).catch(error => setMessage(`Sync test issue: ${String(error)}`))}><Icon name="volume-2" /></button>
              <button type="button" className="btn" data-icon-only aria-label="Played songs" title="Played songs" aria-haspopup="dialog" onClick={() => {
                setPreferencesOpen(false);
                setPlayedSongsOpen(true);
              }}><Icon name="history" /></button>
              <button type="button" className="btn" disabled={busy || !info.midi_loaded || !songKey} onClick={confirmResetSong}><Icon name="rotate-ccw" /> Reset song</button>
              <button type="button" className="btn" data-icon-only aria-label="Done" title="Done" onClick={() => setPreferencesOpen(false)}><Icon name="check" /></button>
            </div>
          </footer>
        </section>
        </Activity>
      </div>}

      {libraryBrowseOpen && <dialog ref={libraryBrowseDialogRef} className="library-browser-dialog motion-dialog" aria-labelledby="library-browser-title"
        onClose={() => { setLibraryBrowseOpen(false); setLibrarySongEdit(null); }}
        onCancel={event => { event.preventDefault(); closeMotionDialog(event.currentTarget); }}
        onKeyDown={event => { if (event.key === "Escape") event.stopPropagation(); }}
        onClick={event => { if (event.target === event.currentTarget) closeMotionDialog(event.currentTarget); }}>
        <div className="library-browser-layout">
          <header className="library-browser-header">
            <span className="library-browser-art" aria-hidden="true"><Icon name="music" /></span>
            <div>
              <h2 id="library-browser-title">MIDI Library</h2>
              <p>{songs.length.toLocaleString()} {songs.length === 1 ? "song" : "songs"}</p>
            </div>
            <button type="button" data-icon-only className="btn library-browser-close" aria-label="Close MIDI library"
              onClick={() => closeMotionDialog(libraryBrowseDialogRef.current)}><Icon name="x" /></button>
          </header>
          <div className="library-browser-search">
            <label className="library-search-field"><Icon name="search" />
              <input className="library-search" type="search" aria-label="Search MIDI library"
                placeholder="Search by title or number" value={libraryBrowseQuery}
                onChange={event => { setLibraryBrowseQuery(event.currentTarget.value); setLibraryBrowsePage(0); setLibrarySongEdit(null); }} />
            </label>
            {libraryBrowseStatus && <p role="status">{libraryBrowseStatus}</p>}
          </div>
          <div ref={libraryBrowseScrollRef} className="library-browser-scroll">
            {browsedSongs.length ? <ul className="library-browser-list">
              {browsedSongs.slice(visibleLibraryPage * libraryBrowsePageSize, (visibleLibraryPage + 1) * libraryBrowsePageSize).map(song => {
                const hasSavedState = savedLibrarySongs.has(song.path) || lockedMixerSongs.has(song.path) ||
                  readSongInstrumentOverrides(song.path).some(override => override.enabled);
                return <li key={song.path}>
                  <div className="library-browser-song">
                    <div className="library-browser-song-title">
                      <strong>{song.title}</strong>
                      {hasSavedState && <span className="library-browser-saved-state">Saved state</span>}
                    </div>
                    <div className="library-browser-actions">
                      <button type="button" className="btn" disabled={busy} onClick={() => void manageLibrarySong(song, { kind: "clone" })}
                        aria-label={`Clone ${song.title}`}>Clone</button>
                      <button type="button" className="btn" disabled={busy}
                        onClick={() => setLibrarySongEdit({ path: song.path, kind: "rename", title: song.title })}
                        aria-label={`Rename ${song.title}`}><Icon name="pencil" /> Rename</button>
                      {hasSavedState && <button type="button" className="btn" disabled={busy}
                        onClick={() => setLibrarySongEdit({ path: song.path, kind: "reset", title: song.title })}
                        aria-label={`Reset song settings for ${song.title}`}><Icon name="rotate-ccw" /> Reset song</button>}
                      <button type="button" className="btn btn-danger" disabled={busy}
                        onClick={() => setLibrarySongEdit({ path: song.path, kind: "delete", title: song.title })}
                        aria-label={`Remove ${song.title} from the library`}><Icon name="trash-2" /> Delete</button>
                    </div>
                  </div>
                  {librarySongEdit?.path === song.path && <form className="library-browser-edit" onSubmit={event => {
                    event.preventDefault();
                    const edit = librarySongEdit;
                    setLibrarySongEdit(null);
                    if (edit.kind === "delete") void manageLibrarySong(song, { kind: "delete" });
                    else if (edit.kind === "reset") void resetLibrarySong(song);
                    else if (edit.title.trim() !== song.title) void manageLibrarySong(song, { kind: "rename", title: edit.title });
                  }}>
                    {librarySongEdit.kind === "rename" ?
                      <input aria-label="New song title" required maxLength={200} value={librarySongEdit.title}
                        onChange={event => setLibrarySongEdit({ ...librarySongEdit, title: event.currentTarget.value })} /> :
                      <p>{librarySongEdit.kind === "reset"
                        ? song.path === songKey && info.midi_loaded
                          ? "Clear saved settings? The current song will stop and reload with its defaults."
                          : "Clear this song’s saved mixer, SoundFont, instrument, and playback settings?"
                        : "Remove this song from the library? The MIDI file and playlist entries will be kept."}</p>}
                    <button type="button" className="btn" onClick={() => setLibrarySongEdit(null)}>Cancel</button>
                    <button type="submit" className={`btn ${librarySongEdit.kind === "rename" ? "btn-primary" : "btn-danger"}`}
                      disabled={busy || (librarySongEdit.kind === "rename" && !librarySongEdit.title.trim())}>
                      {librarySongEdit.kind === "rename" ? "Save title" : librarySongEdit.kind === "reset" ? "Reset song" : "Remove song"}
                    </button>
                  </form>}
                </li>;
              })}
            </ul> : <p className="library-browser-empty">{songs.length ? "No matching songs." : "The MIDI library is empty."}</p>}
          </div>
          {libraryBrowsePageCount > 1 && <nav className="library-browser-pagination" aria-label="MIDI library pages">
            <button type="button" className="btn" disabled={visibleLibraryPage === 0}
              onClick={() => { setLibraryBrowsePage(visibleLibraryPage - 1); setLibrarySongEdit(null); }}>Previous</button>
            <span>Page {visibleLibraryPage + 1} of {libraryBrowsePageCount}</span>
            <button type="button" className="btn" disabled={visibleLibraryPage + 1 >= libraryBrowsePageCount}
              onClick={() => { setLibraryBrowsePage(visibleLibraryPage + 1); setLibrarySongEdit(null); }}>Next</button>
          </nav>}
        </div>
      </dialog>}
      {playedSongsOpen && <dialog ref={playedSongsDialogRef} className="played-songs-dialog motion-dialog" aria-labelledby="played-songs-title"
        onClose={() => setPlayedSongsOpen(false)}
        onCancel={event => { event.preventDefault(); closeMotionDialog(event.currentTarget); }}
        onClick={event => { if (event.target === event.currentTarget) closeMotionDialog(event.currentTarget); }}>
        <section className="played-songs">
          <header className="played-songs-heading">
            <h2 id="played-songs-title"><Icon name="history" /> Played Songs</h2>
            <div className="played-songs-header-actions">
              <button data-icon-only type="button" className="preferences-close" aria-label="Close played songs" onClick={() => closeMotionDialog(playedSongsDialogRef.current)}><Icon name="x" /></button>
            </div>
          </header>
          {playedSongsError && <div className="library-empty" role="status">{playedSongsError}</div>}
          {!playedSongsError && !playedSongs && <div className="library-empty">Loading playback history…</div>}
          {!playedSongsError && playedSongs?.length === 0 && <div className="library-empty">No songs played yet.</div>}
          {Boolean(playedSongs?.length) && <ul className="played-songs-list">
            {playedSongs?.map(song => {
              const selected = selectedPlayedSong === song.id;
              return <li key={song.id} className={`library-song${selected ? " library-song-selected" : ""}`}>
                <button type="button" className="played-song-details" aria-expanded={selected} onClick={() => setSelectedPlayedSong(selected ? null : song.id)}>
                  <span className="song-title"><MarqueeLabel text={song.title} /></span>
                  <span className="played-song-meta">
                    <time dateTime={song.playedAt}>{playedSongDate.format(new Date(song.playedAt))}</time>
                    <span>{formatTime(song.playedSeconds)} played</span>
                  </span>
                </button>
                <SongActionsExpand open={selected}>{() => <div className="library-song-actions">{librarySongButtons(song, true)}</div>}</SongActionsExpand>
              </li>;
            })}
          </ul>}
        </section>
      </dialog>}

      <div className="two-column-layout workspace-panels">

      <section className="lyrics-workspace" aria-label="Lyrics">
        {displayedMainSuggestion && <section ref={mainSuggestionsRef}
          className={`lyrics-suggestions${visibleMainSuggestion ? "" : " is-exiting"}`}
          aria-label="Suggested next" inert={!visibleMainSuggestion}
          onPointerDown={() => { mainSuggestionInteraction.current = performance.now(); }}
          onAnimationEnd={event => {
            if (event.target === event.currentTarget && event.animationName === "suggestions-exit" && !visibleMainSuggestion) {
              setLastMainSuggestion(null);
            }
          }}>
          <button type="button" className="lyrics-suggestion-toggle" aria-expanded={mainSuggestionExpanded}
            aria-controls={mainSuggestionExpanded ? "main-suggestion-actions" : undefined} title={displayedMainSuggestion.song.title}
            onClick={() => setExpandedMainSuggestion(mainSuggestionExpanded ? null : { songKey, path: displayedMainSuggestion.song.path })}>
            <span className="lyrics-suggestion-icon"><Icon name="music" /></span>
            <span className="lyrics-suggestion-text">
              <span className="lyrics-suggestion-label">Suggested next</span>
              <span className="song-title" key={displayedMainSuggestion.song.path}><MarqueeLabel text={displayedMainSuggestion.song.title} /></span>
            </span>
            <Icon name="chevron-down" className="lyrics-suggestion-chevron" />
          </button>
          <div className="lyrics-suggestions-navigation">
            {(visibleMainSuggestion ? hasMoreMainSuggestions : lastMainSuggestion?.hasMore) && <button type="button" data-icon-only className="lyrics-suggestions-next"
              aria-label="Show another suggested song" onClick={advanceMainSuggestion}><Icon name="chevron-down" /></button>}
            <button type="button" data-icon-only aria-label="Dismiss song suggestions"
              onClick={() => {
                setDismissedSuggestionsFor(songKey);
                setExpandedMainSuggestion(null);
              }}><Icon name="x" /></button>
          </div>
          <SongActionsExpand open={mainSuggestionExpanded}>{() => <div id="main-suggestion-actions" className="lyrics-suggestion-actions">
            <button type="button" className="lyrics-suggestion-play" disabled={busy}
              onClick={() => void playSongFromCollection(displayedMainSuggestion.song.path)}><Icon name="play" /> Play</button>
            <button type="button" disabled={busy}
              onClick={() => void loadSongWithPlaybackGuard(displayedMainSuggestion.song.path)}><Icon name="arrow-down" /> Load</button>
            <button type="button" onClick={() => addSongToQueue(displayedMainSuggestion.song.path)}><Icon name="list-plus" /> Queue</button>
            <button type="button" aria-label={`Add ${displayedMainSuggestion.song.title} to playlist`}
              onClick={() => void addToPlaylist(displayedMainSuggestion.song.path)}><Icon name="list-music" /> Playlist</button>
          </div>}</SongActionsExpand>
        </section>}
        <div className="collapse-body"><div className="lyrics-screen">
          <div className="lyrics-font-controls" aria-label="Lyrics font size">
            <button data-icon-only type="button" aria-label="Decrease lyrics font size" onClick={() => setLyricsFontSize(size => Math.max(20, size - 2))}><Icon name="minus" /></button>
            <button data-icon-only type="button" aria-label="Increase lyrics font size" onClick={() => setLyricsFontSize(size => Math.min(64, size + 2))}><Icon name="plus" /></button>
          </div>
          {lyrics.lyricsAvailable ? (
            <>
              <div className="lyrics-lines-viewport" ref={lyricsViewportRef} aria-live="off" style={{ fontSize: `${lyricsFontSize}px` }}>
                <div ref={mainLyricSlot} className="main-lyric-slot" />
              </div>
              <div className={`live-lyric-status${sectionLyricsDocked ? " is-hidden" : ""}`} aria-hidden={sectionLyricsDocked}>
                <div className="lyrics-countdown">
                  {lyrics.nextHighlightSeconds !== null && lyrics.nextHighlightSeconds >= 5
                    ? `NEXT ${lyrics.nextHighlightKind || "LYRIC"} IN ${String(Math.floor(Math.ceil(lyrics.nextHighlightSeconds) / 60)).padStart(2, "0")}:${String(Math.ceil(lyrics.nextHighlightSeconds) % 60).padStart(2, "0")}`
                    : " "}
                </div>
              </div>
            </>
          ) : (
            <div className="lyrics-empty">
              {songKey ? "No embedded MIDI lyrics found in this song." : (userName && launchGreeting) || "Load a MIDI file containing embedded lyrics."}
              {!songKey && showLibraryDownload && (
                <div className="lyrics-download-status">
                  Downloading MIDI library… <strong>{libraryPercent}%</strong>
                </div>
              )}
            </div>
          )}
        </div>
        </div>
      </section>

      <section id="app-playlist" className={`playlist-panel collapsible-panel${desktopLayout ? "" : ` mobile-drawer-panel ${drawerClass("playlist")}`}`} data-section-slide={desktopLayout ? undefined : sectionSlideDirection("playlist")} inert={!desktopLayout && closingDrawer === "playlist"} onTransitionEnd={event => finishDrawerClose("playlist", event)}>
        <div className="section-title-row playlist-toolbar">
          <div className="playlist-heading">
            <h2>Playlist</h2>
            <button type="button" className="playlist-import-midi" disabled={selectedPlaylist === "" || busy}
              onClick={() => void importPlaylistMidi()}><Icon name="plus" /> Import MIDI</button>
          </div>
          <div className="playlist-actions">
            <AppSelect aria-label="Playlist" value={selectedPlaylist} onChange={value => setSelectedPlaylist(value ? Number(value) : "")}>
              {playlists.length === 0 && <option value="">No playlists yet</option>}
              {playlists.map(p => <option key={p.id} value={p.id}>{p.name}</option>)}
            </AppSelect>
            <details className="playlist-tools-menu" ref={playlistToolsRef} onKeyDown={event => {
              if (event.key !== "Escape" || !event.currentTarget.open) return;
              event.preventDefault();
              event.stopPropagation();
              closePlaylistTools();
              event.currentTarget.querySelector("summary")?.focus();
            }}>
              <summary>Manage playlists <Icon name="chevron-down" /></summary>
              <div className="playlist-tools-popover">
                <button type="button" onClick={() => { closePlaylistTools(); void createPlaylist(); }}><Icon name="plus" /> New playlist…</button>
                <button type="button" onClick={() => { closePlaylistTools(); void renameSelectedPlaylist(); }} disabled={selectedPlaylist === ""}><Icon name="pencil" /> Rename playlist…</button>
                <hr className="playlist-tools-divider" />
                <button type="button" onClick={() => { closePlaylistTools(); void backupPlaylists(); }}><Icon name="download" /> Export playlist backup…</button>
                <button type="button" onClick={() => { closePlaylistTools(); void importPlaylists(); }}><Icon name="upload" /> Import playlist backup…</button>
                <hr className="playlist-tools-divider" />
                <button type="button" className="danger-action" onClick={() => { closePlaylistTools(); void deleteSelectedPlaylist(); }} disabled={selectedPlaylist === ""}><Icon name="trash-2" /> Delete playlist…</button>
              </div>
            </details>
          </div>
        </div>
        <div className="playlist-options-row">
          <label className="playlist-autoplay-toggle"><input type="checkbox" checked={playlistAutoplay} disabled={selectedPlaylist === ""} onChange={e => { const enabled = e.target.checked; setPlaylistAutoplay(enabled); if (selectedPlaylist !== "") localStorage.setItem(`pixel-synth-playlist-autoplay-${selectedPlaylist}`, String(enabled)); }} /><span className="playlist-autoplay-switch" /><span>Autoplay next song</span></label>
          <div className="playlist-duration-total">{playlistSongs.length} {playlistSongs.length === 1 ? "song" : "songs"} · {formatSongDuration(playlistSongs.reduce((sum, path) => sum + (playlistDurations[path] ?? 0), 0))}</div>
        </div>
        <div ref={playlistListRef} className="playlist-track-list" onPointerMove={e => movePlaylistDragAt(e.clientY)} onPointerUp={() => void finishPlaylistDrag()} onPointerCancel={() => void finishPlaylistDrag()}>
          {playlistSongs.map((path, index) => {
            const song = songsByPath.get(path);
            const title = song?.title || path.split(/[\\/]/).pop() || path;
            const isCurrent = songKey === path;
            const selected = selectedPlaylistSong === path;
            const toggle = () => setSelectedPlaylistSong(current => current === path ? null : path);
            return <div data-playlist-index={index} className={`playlist-track ${isCurrent ? (lyrics.playing ? "playlist-track-playing" : "playlist-track-loaded") : ""} ${draggingPlaylistIndex === index ? "playlist-track-dragging" : ""}`} key={path} onClick={toggle} onPointerEnter={() => movePlaylistDrag(index)} onContextMenu={e => { e.preventDefault(); setSelectedPlaylistSong(path); setPlaylistContext({x:Math.min(e.clientX, window.innerWidth-230),y:Math.min(e.clientY, window.innerHeight-170),path}); }}>
              <span className="playlist-track-number">{String(index + 1).padStart(2, "0")}</span>
              <PlaylistSongTitle title={title} expanded={selected} onToggle={toggle} />
              <span className="playlist-track-duration">{formatSongDuration(playlistDurations[path] ?? 0)}</span>
              <SongActionsExpand open={selected}>{() => <div className="playlist-track-controls" onClick={e => e.stopPropagation()}>
                <button type="button" className="btn song-play-btn playlist-action" aria-label={`Play ${title}`} onClick={() => void playSongFromCollection(path)}><Icon name="play" /> Play</button>
                <button type="button" className="btn playlist-action" aria-label={`Load ${title}`} onClick={() => void loadSongWithPlaybackGuard(path)}><Icon name="arrow-down" /> Load</button>
                <button type="button" className="btn playlist-action" aria-label={`More actions for ${title}`} onPointerDown={e => e.stopPropagation()} onClick={e => { e.preventDefault(); e.stopPropagation(); const r=e.currentTarget.getBoundingClientRect(); setPlaylistContext({x:Math.max(8,Math.min(r.right-230,window.innerWidth-238)),y:Math.max(8,Math.min(r.bottom,window.innerHeight-170)),path}); }}><Icon name="ellipsis" /> More</button>
                <button data-icon-only type="button" className="playlist-drag-handle" aria-label={`Drag ${title} to reorder`} onClick={e => e.stopPropagation()} onPointerDown={e => { beginPlaylistDrag(index, e); e.currentTarget.setPointerCapture(e.pointerId); }} onPointerMove={e => movePlaylistDragAt(e.clientY)} onPointerUp={() => void finishPlaylistDrag()} onPointerCancel={() => void finishPlaylistDrag()}><Icon name="grip-vertical" /></button>
              </div>}</SongActionsExpand>
            </div>;
          })}
          {playlistSongs.length === 0 && <div className="library-empty">{selectedPlaylist === ""
            ? "Choose or create a playlist to add songs."
            : "Import MIDI files or add songs from your song library."}</div>}
        </div>
      </section>
      </div>

      <section id="app-mixer" ref={mixerSectionRef} aria-label="Mixer"
        className={desktopLayout ? "desktop-mixer" : `mixer-section mobile-drawer-panel ${drawerClass("mixer")}${sectionLyricsVisible ? " has-docked-lyrics" : ""}`}
        data-section-slide={desktopLayout ? undefined : sectionSlideDirection("mixer")}
        inert={desktopLayout ? !desktopMixerExpanded : closingDrawer === "mixer"} onTransitionEnd={event => finishDrawerClose("mixer", event)}>
        <div className="section-title-row mixer-section-toolbar">
          <div className="mixer-title-actions">
            <h2 className="mixer-panel-title">MIXER</h2>
            <div className="mixer-utility-actions">
              <button type="button" className="btn mixer-lock-toggle" aria-label="Mixer lock" aria-pressed={mixerLocked}
                disabled={busy || !songKey || !info.midi_loaded}
                title={mixerLocked ? "Unlock mixer controls" : "Lock mixer controls"}
                onClick={() => setSongMixerLocked(songKey, !mixerLocked)}><Icon name="lock" />{mixerLocked ? "LOCKED" : "LOCK"}</button>
              <button type="button" className="quick-mute-toggle" title="Mute the voice melody and other channels except percussion and bass. Use channel 2 as the bass fallback." disabled={busy || mixerLocked} onClick={applyQuickMute}><Icon name="volume-x" /><MarqueeLabel text="QUICK MUTE" /></button>
              <button type="button" disabled={mixerLocked} className="unmute-all-toggle" onClick={unmuteAllChannels}><Icon name="volume-2" /><MarqueeLabel text="UNMUTE ALL" /></button>
              {advancedAudio && <button type="button" disabled={mixerLocked} className="monitor-mode-toggle" aria-pressed={monitorModeEnabled}
                onClick={() => setMonitorModeEnabled(enabled => !enabled)}><MarqueeLabel text="MONITOR MODE" /></button>}
            </div>
          </div>
        </div>
        <div className="collapse-body">
          {advancedAudio && (desktopLayout ? <div className="mixer-output-faders desktop-mixer-outputs">
            {([
              { label: "Main output", icon: "volume-2", value: mainOutputPercent, setValue: setMainOutputPercent },
              { label: "Monitor output", icon: "headphones", value: monitorOutputPercent, setValue: setMonitorOutputPercent },
            ] as const).map(({ label, icon, value, setValue }) => <label key={label} className="mixer-output-level">
              <Icon name={icon} /> {label} <b>{value}%</b>
              <GuardedRange disabled={mixerLocked} aria-label={`${label} level percentage`} min="0" max="100" value={value} onValueChange={setValue} />
            </label>)}
          </div> : <details className="mixer-output-faders">
            <summary>
              <span className="mixer-output-level"><Icon name="volume-2" /> MAIN OUTPUT <b>{mainOutputPercent}%</b></span>
              <span className="mixer-output-level monitor"><Icon name="headphones" /> MONITOR OUTPUT <b>{monitorOutputPercent}%</b></span>
              <Icon name="chevron-down" className="mixer-output-chevron" />
            </summary>
            <div className="mixer-output-sliders">
              <label className="mixer-output-fader"><GuardedRange disabled={mixerLocked} aria-label="Main output level percentage" min="0" max="100" step="1" value={mainOutputPercent} onValueChange={value => setMainOutputPercent(value)} /></label>
              <label className="mixer-output-fader monitor"><GuardedRange disabled={mixerLocked} aria-label="Monitor output level percentage" min="0" max="100" step="1" value={monitorOutputPercent} onValueChange={value => setMonitorOutputPercent(value)} /></label>
            </div>
          </details>)}
          {!desktopLayout && <div className="mobile-channel-selector" aria-label="Select mixer channel">
            <div className="mixer-tile-grid"
              onPointerDownCapture={() => { suppressMixerGridClick.current = false; }}
              onClickCapture={event => {
                // Auto-scroll can put another tile under the touch before WebView emits its click.
                if (event.detail === 0 || !suppressMixerGridClick.current) return;
                suppressMixerGridClick.current = false;
                event.preventDefault();
                event.stopPropagation();
              }}>
              {channels.map((channel, index) => {
                const instrument = lyrics.channelInstruments[index] || channelName(index);
                const solo = momentarySolo === null ? channel.solo : momentarySolo === channel.channel;
                const muted = channel.muted && momentarySolo !== channel.channel;
                const isSoloDimmed = hasSolo && !solo;
                return <div key={`mobile-channel-${channel.channel}`} className="channel-tile-wrap">
                  <div className={`channel-tile ${selectedMobileMixerChannel === channel.channel ? "is-selected" : ""} ${muted || isSoloDimmed ? "is-muted" : ""} ${solo ? "is-solo" : ""}`}>
                    <button type="button" className="channel-tile-select" aria-label={`Channel ${index + 1}, ${instrument}`}
                      title={instrument} aria-pressed={selectedMobileMixerChannel === channel.channel}
                      onPointerDown={event => startMixerTilePress(event, channel.channel)}
                      onPointerMove={moveMixerTilePress}
                      onPointerUp={finishMixerTilePress}
                      onPointerCancel={stopMixerTilePress}
                      onLostPointerCapture={stopMixerTilePress}
                      onContextMenu={event => event.preventDefault()}
                      onClick={() => selectMixerChannel(channel.channel)} />
                    <span className="channel-tile-top">
                      <MixerChannelNumber index={index} voiceMelody={index === voiceMelodyChannel} percussion={info.midi_loaded && detectedPercussionChannels[index]} bass={info.midi_loaded && detectedBassChannels[index]} />
                      <MidiOutIndicator channel={index} />
                      <ChannelTileEq channel={index} gains={channel.eq} onOpen={origin => {
                        eqZoomOrigin.current = origin;
                        setEqChannelIndex(index);
                      }} />
                    </span>
                    <span className="channel-tile-name"><MarqueeLabel text={instrument} /></span>
                    <ChannelPeakMeters channel={index} advanced={advancedAudio} mainMuted={muted || isSoloDimmed} />
                    <span className="channel-tile-state">{muted ? "MUTED" : solo ? "SOLO" : "ACTIVE"}</span>
                  </div>
                  <div className="channel-tile-actions" aria-label={`Channel ${index + 1} mute and solo controls`}>
                    <button type="button" disabled={mixerLocked} aria-label={`Channel ${index + 1} ${channel.muted ? "unmute" : "mute"}`} aria-pressed={channel.muted} className={channel.muted ? "tile-toggle tile-mute is-active" : "tile-toggle tile-mute"} onClick={() => updateChannel(index, { muted: !channel.muted })}>M</button>
                    <button type="button" disabled={mixerLocked} aria-label={`Channel ${index + 1} ${channel.solo ? "disable solo" : "solo"}`} aria-pressed={channel.solo} className={channel.solo ? "tile-toggle tile-solo is-active" : "tile-toggle tile-solo"} onClick={() => updateChannel(index, { solo: !channel.solo })}>S</button>
                  </div>
                </div>;
              })}
            </div>
          </div>}
          <div className={desktopLayout ? "desktop-mixer-bank" : `mobile-mixer-editor ${displayedMixerChannel === null ? "is-closed" : selectedMobileMixerChannel === null ? "is-open is-exiting" : "is-open"}`}
            inert={!desktopLayout && selectedMobileMixerChannel === null}
            onAnimationEnd={event => {
              if (event.target === event.currentTarget && event.animationName === "mixer-strip-slide-down") setExitingMixerChannel(null);
            }}>
          {(desktopLayout || displayedMixerChannel !== null) && <div className="mixer-scroll" tabIndex={desktopLayout ? 0 : undefined}
            role={desktopLayout ? "region" : undefined} aria-label={desktopLayout ? "MIDI channel strips" : undefined}><div className="channel-bank">
            {channels.map((channel, index) => {
              if (!desktopLayout && channel.channel !== displayedMixerChannel) return null;
              const liveMix = liveChannelMix?.songKey === songKey ? liveChannelMix.values[channel.channel] : null;
              const volume = channel.volumeOverride ? channel.volume : liveMix?.[0] ?? channel.volume;
              const pan = channel.panOverride ? channel.pan : liveMix?.[1] ?? channel.pan;
              const forcedOutput = info.midi_loaded && forceMidiOut?.enabled
                ? detectedPercussionChannels[index] ? forceMidiOut.percussionOutput
                  : detectedBassChannels[index] ? forceMidiOut.bassOutput : null
                : null;
              const autoPercussion = info.midi_loaded ? detectedPercussionChannels[index] : index === 9;
              const detectedChannelType = autoPercussion ? "percussion" : "melodic";
              const channelType = percussionModes[index] === null
                ? (desktopLayout ? detectedChannelType : "auto")
                : percussionModes[index] ? "percussion" : "melodic";
              const usesPercussionDefault = (percussionModes[index] ?? autoPercussion) &&
                (index === 9 || (index === 10 && detectedPercussionChannels[index]));
              const defaultSoundfont = (usesPercussionDefault ? percussionSoundfont : undefined) ?? enabledSoundfonts[0];
              const defaultSoundfontName = defaultSoundfont?.path.split(/[\\/]/).pop() || "NO SOUNDFONT ENABLED";
              const soundfontStatus = channelSoundfontStatus[index];
              const soundfontStatusClass = soundfontStatus.includes("FAILED") ? "is-error"
                : soundfontStatus.includes("APPLYING") ? "is-pending"
                : soundfontStatus.includes("UNAVAILABLE") ? "is-warning" : "is-ready";
              const solo = momentarySolo === null ? channel.solo : momentarySolo === channel.channel;
              const muted = channel.muted && momentarySolo !== channel.channel;
              const isSoloDimmed = hasSolo && !solo;
              const programOverride = instrumentOverrides[index];
              const midiProgramName = lyrics.channelInstruments[index] || channelName(index);
              const currentProgramName = programOverride?.enabled
                ? availableSoundFontPrograms.find(({ program }) => program === programOverride.program)?.name
                  ?? GM_PROGRAMS[programOverride.program]
                : midiProgramName;
              const routingSelectors = <>
                  <div className="channel-mode-row">
                    <label htmlFor={`mode-${index}`} className="mobile-hide-control-label">{desktopLayout ? "TYPE" : "CHANNEL MODE"}</label>
                    <AppSelect condensed marquee disabled={mixerLocked} id={`mode-${index}`}
                      aria-label={`Channel ${index + 1} type`} value={channelType}
                      onChange={value => void updateChannelPercussionMode(index, desktopLayout && value === detectedChannelType ? "auto" : value)}>
                      {!desktopLayout && <option value="auto">AUTO{detectedPercussionChannels[index] ? " · PERCUSSION" : ""}</option>}
                      <option value="melodic">{desktopLayout ? "MELODY" : "MELODIC"}</option>
                      <option value="percussion">{desktopLayout ? "DRUMS" : "PERCUSSION"}</option>
                    </AppSelect>
                  </div>
                  <div className="external-midi-row">
                    <label htmlFor={`midi-out-${index}`} className="mobile-hide-control-label">{desktopLayout ? "MIDI OUT" : "MIDI OUTPUT"}</label>
                    {forcedOutput ? <button type="button" id={`midi-out-${index}`} className="btn forced-midi-route"
                      disabled={forceMidiOutBusy || mixerLocked}
                      onClick={() => void promptDisableForceMidiOut()}>
                      <MarqueeLabel text={`${midiOutputDevices.find(device => device.id === forcedOutput)?.name ?? "Saved port unavailable"} (Forced)`} />
                    </button> : <AppSelect condensed marquee id={`midi-out-${index}`} aria-label={`Channel ${index + 1} external MIDI output`} disabled={mixerLocked || !info.initialized || !info.midi_loaded} value={channel.externalMidiOutput ?? ""} onChange={value => updateChannel(index, { externalMidiOutput: value || null })}>
                      <option value="">{desktopLayout ? "INTERNAL" : "INTERNAL · FLUIDSYNTH"}</option>
                      {channel.externalMidiOutput && !midiOutputDevices.some(device => device.id === channel.externalMidiOutput) &&
                        <option value={channel.externalMidiOutput} disabled>Internal · Saved port unavailable</option>}
                      {midiOutputDevices.map(device => <option key={device.id} value={device.id}>{device.name}</option>)}
                    </AppSelect>}
                  </div>
              </>;
              const routing = <>
                  <div className="channel-name channel-program-select" title={desktopLayout || programOverride?.enabled ? currentProgramName : `AUTO - ${midiProgramName}`}>
                    <AppSelect
                      condensed marquee
                      aria-label={`Channel ${index + 1} program`}
                      disabled={mixerLocked}
                      displayLabel={desktopLayout ? currentProgramName : undefined}
                      value={programOverride?.enabled ? String(programOverride.program) : "auto"}
                      onChange={value => value === "auto"
                        ? void updateChannelInstrumentOverride(index, false, programOverride?.program ?? 0)
                        : void updateChannelInstrumentOverride(index, true, Number(value))}
                    >
                      <option value="auto">{desktopLayout ? "Follow MIDI" : `AUTO - ${midiProgramName}`}</option>
                      {availableSoundFontPrograms.filter(({ program }) => Number.isInteger(program) && program >= 0 && program <= 127).map(({ name, program }) => <option key={program} value={program}>{name}</option>)}
                    </AppSelect>
                  </div>
                  <div className="channel-sf-row">
                    <AppSelect condensed marquee disabled={mixerLocked} aria-label={`Channel ${index + 1} SoundFont`} value={channelSoundfonts[index] ?? PRIORITY_DEFAULT} onChange={value => void updateChannelSoundfont(index, value)}>
                      <option value={PRIORITY_DEFAULT}>{desktopLayout ? defaultSoundfontName : `DEFAULT · ${defaultSoundfontName}`}</option>
                      {soundfonts.map(sf => <option key={sf.path} value={sf.path} disabled={sf.id === null}>P{sf.priority} · {sf.path.split(/[\\/]/).pop()}{sf.id === null ? " (OFF)" : ""}</option>)}
                    </AppSelect>
                    {(!desktopLayout || soundfontStatusClass !== "is-ready") &&
                      <small className={`channel-sf-status ${soundfontStatusClass}`}>{soundfontStatus}</small>}
                  </div>
                  {desktopLayout ? <div className="desktop-compact-routing">{routingSelectors}</div> : routingSelectors}
              </>;
              const sends = <>
                  <div className="reverb-send-group mobile-fader-row"><label htmlFor={`reverb-${index}`}>REVERB <b>{channel.reverbDepth}%</b></label><GuardedRange disabled={mixerLocked} id={`reverb-${index}`} aria-label={`${channelName(index)} reverb depth`} min="0" max="100" step="1" value={channel.reverbDepth} style={{ "--range-progress": `${channel.reverbDepth}%` } as CSSProperties} onValueChange={value => updateChannel(index, { reverbDepth: value })} /><div className="reverb-send-note">CHANNEL REVERB SEND</div></div>
                  {advancedAudio && <div className="monitor-send-group mobile-fader-row"><label htmlFor={`monitor-send-${index}`}>MON OUT <b>{channel.monitorSend}%</b></label><GuardedRange disabled={mixerLocked} id={`monitor-send-${index}`} aria-label={`${channelName(index)} monitor send`} min="0" max="100" step="1" value={channel.monitorSend} style={{ "--range-progress": `${channel.monitorSend}%` } as CSSProperties} onValueChange={value => updateChannel(index, { monitorSend: value })} /><div className="monitor-send-note">HEADPHONES · LIVE SEND</div></div>}
              </>;
              const level = <>
                  <ChannelPeakMeters channel={index} advanced={advancedAudio} mainMuted={muted || isSoloDimmed} labelled={!desktopLayout} />
                  <div className="meter-volume-row">
                    <div className="fader-group mobile-fader-row">
                      <label htmlFor={`vol-${index}`}>{desktopLayout ? "VOL" : "VOLUME"} <b>{volume}</b></label>
                      <div className="fader-well"><GuardedRange disabled={mixerLocked} id={`vol-${index}`} aria-label={`${channelName(index)} volume`} min="0" max="127" value={volume} style={{ "--range-progress": `${(volume / 127) * 100}%` } as CSSProperties} onValueChange={value => updateChannel(index, { volume: value })} /></div>
                    </div>
                  </div>
              </>;
              const panReadout = pan === 64 ? "C" : pan < 64 ? `L${64 - pan}` : `R${pan - 64}`;
              const panControl = <div className="pan-group mobile-fader-row">
                <label htmlFor={`pan-${index}`}>PAN <b>{panReadout}</b></label>
                <GuardedRange disabled={mixerLocked} id={`pan-${index}`} min="0" max="127" value={pan}
                  style={{ "--range-progress": `${(pan / 127) * 100}%` } as CSSProperties} onValueChange={value => updateChannel(index, { pan: value })} />
                <div className="pan-ends"><span>L</span><span>R</span></div>
              </div>;
              return (
                <article
                  className={`channel-strip ${muted || isSoloDimmed ? "strip-muted" : ""} ${solo ? "strip-solo" : ""}${desktopLayout ? "" : " mobile-channel-active"}`}
                  aria-label={`Channel ${index + 1}`}
                  key={channel.channel}
                  onTouchStart={e => { const t = e.touches[0]; mobileStripTouchStartRef.current = { x: t.clientX, y: t.clientY }; }}
                  onTouchEnd={e => { const start = mobileStripTouchStartRef.current; mobileStripTouchStartRef.current = null; if (desktopLayout || androidLandscape || !start) return; const t = e.changedTouches[0]; const dy = t.clientY - start.y; const dx = t.clientX - start.x; if (dy > 65 && Math.abs(dy) > Math.abs(dx) * 1.25) closeMixerChannel(); }}
                >
                  <div className="strip-top">
                    <span className="channel-number">
                      <MixerChannelNumber index={index} voiceMelody={index === voiceMelodyChannel} percussion={info.midi_loaded && detectedPercussionChannels[index]} bass={info.midi_loaded && detectedBassChannels[index]} />
                    </span>
                    <MidiOutIndicator channel={index} />
                    <div className="channel-strip-toggles" role="group" aria-label={`Channel ${index + 1} strip controls`}>
                      <button type="button" disabled={mixerLocked} className={`toggle${channel.muted ? " active-mute" : ""}`} aria-label={`Mute channel ${index + 1}`} aria-pressed={channel.muted} onClick={() => updateChannel(index, { muted: !channel.muted })}>M</button>
                      <button type="button" disabled={mixerLocked} className={`toggle${channel.solo ? " active-solo" : ""}`} aria-label={`Solo channel ${index + 1}`} aria-pressed={channel.solo} onClick={() => updateChannel(index, { solo: !channel.solo })}>S</button>
                      {desktopLayout ? <ChannelTileEq channel={index} gains={channel.eq} onOpen={origin => {
                        eqZoomOrigin.current = origin;
                        setEqChannelIndex(index);
                      }} /> : <button type="button" className="toggle channel-eq-launch" aria-haspopup="dialog"
                        aria-label={`EQ settings for channel ${index + 1}`} onClick={() => setEqChannelIndex(index)}>EQ</button>}
                    </div>
                  </div>
                  {desktopLayout && <>
                    <div className="desktop-strip-performance">
                      <div className="desktop-strip-level">
                        <span className="desktop-strip-instrument" title={currentProgramName}>
                          {currentProgramName}
                        </span>
                        {level}
                      </div>
                      <div className="desktop-strip-sends">
                        <StripKnob caption="PAN" label={`Channel ${index + 1} pan`} value={pan}
                          readout={panReadout} max={127} neutral={64} disabled={mixerLocked}
                          onChange={value => updateChannel(index, { pan: value })} />
                        <StripKnob caption="REV" label={`Channel ${index + 1} reverb`} value={channel.reverbDepth}
                          readout={`${channel.reverbDepth}%`} max={100} disabled={mixerLocked}
                          onChange={value => updateChannel(index, { reverbDepth: value })} />
                        {advancedAudio && <StripKnob caption="MON" label={`Channel ${index + 1} monitor out`} value={channel.monitorSend}
                          readout={`${channel.monitorSend}%`} max={100} disabled={mixerLocked}
                          onChange={value => updateChannel(index, { monitorSend: value })} />}
                      </div>
                    </div>
                    {routing}
                  </>}
                  {!desktopLayout && routing}
                  {!desktopLayout && level}
                  {!desktopLayout && <div className="mobile-volume-control" aria-label={`Channel ${index + 1} volume control`}>
                    <label htmlFor={`mobile-vol-${index}`}>VOLUME <b>{volume}</b></label>
                    <GuardedRange disabled={mixerLocked} id={`mobile-vol-${index}`} aria-label={`${channelName(index)} volume`} min="0" max="127" value={volume} style={{ "--range-progress": `${(volume / 127) * 100}%` } as CSSProperties} onValueChange={value => updateChannel(index, { volume: value })} />
                  </div>}
                  {!desktopLayout && <>{panControl}{sends}</>}
                </article>
              );
            })}
          </div>
        </div>}
          </div>
        </div>
      </section>
      {sectionLyricsVisible && <div ref={sectionLyricSlot} className="section-docked-lyrics" aria-live="off" />}
      {sectionLyricsVisible && sectionLyricsDocked && activeNavigationSection &&
        <button type="button" className="section-lyrics-return" aria-label="Return to main lyrics"
          onClick={() => navigateCompactSection(activeNavigationSection)} />}

      <footer ref={playbackDockRef} className={`playback-dock player-transport ${playbackDockStatus}`} aria-label="Playback controls">
        <div className="lyrics-progress dock-song-progress" hidden={!showDockDownload && !info.midi_loaded}
          aria-hidden={!showDockDownload} role={showDockDownload ? "progressbar" : undefined}
          aria-label={showUpdateDownload ? "App update download" : showLibraryDownload ? "MIDI library download" : undefined}
          aria-valuenow={showDockDownload ? dockProgress : undefined}>
          <span key={showUpdateDownload ? "update" : showLibraryDownload ? "library" : "song"} ref={showDockDownload ? null : dockProgressRef}
            style={{ transform: `scaleX(${dockProgress / 100})` }} />
        </div>
        <div className="dock-transport">
          <button data-icon-only type="button" className="play-btn" aria-label="Play" disabled={busy || !info.midi_loaded || lyrics.playing} title="Play (Ctrl+Space)" onClick={() => void togglePlayback()}><Icon name="play" /></button>
          <button data-icon-only type="button" className="stop-btn" aria-label="Stop" disabled={busy || stopping || !info.midi_loaded || !lyrics.playing} title="Stop (Ctrl+Space)" onClick={() => void togglePlayback()}><Icon name="square" /></button>
          <button data-icon-only type="button" className="next-btn" aria-label="Next song" disabled={busy || advancing || !nextSong} onClick={() => void advanceSong(true)}><Icon name="skip-forward" /></button>
        </div>
        {!panicInPlayerControls && <button type="button" className="panic-button dock-panic-button" onClick={() => void panicMidi()} title="Panic MIDI (Ctrl+P)">Panic</button>}
        <div className="dock-chord-display">
          <small>Chord</small>
          <strong>{currentChord ? chordNameAt(currentChord) : "?"}</strong>
          <div className="dock-chord-history">{recentChords.map((cue, index) => <span key={`${cue.tick}-${index}`} className={index === recentChords.length - 1 ? "is-current" : ""}>{chordNameAt(cue)}</span>)}</div>
        </div>
        <div className="dock-stepper dock-tempo-stepper"><small>TEMPO (BPM)</small>{tempoStepper}</div>
        {advancedAudio && !isLandscape && <div className="dock-metronome-control">{metronomeControl}</div>}
        <div className="dock-stepper dock-transpose-stepper"><small>KEY</small>{transposeStepper}</div>
        <div className="landscape-dock-sliders">{bottomDockSliders}</div>
        {desktopLayout && <span className="desktop-dock-status system-message-text" role="status" title={engineError || message}>{engineError || message}</span>}
      </footer>
      {toastMessages.length > 0 && <div className="app-toast-stack" aria-live="polite" aria-relevant="additions text">{toastMessages.map(toast => <div key={toast.id} className={`app-toast ${/failed|could not|error|no \.mid|no loaded|contains bank|not found|not available|unavailable|cannot change|program change failed/i.test(toast.text) ? "app-toast-error" : ""}`} role="status">{busy && /opening|scanning/i.test(toast.text) && <span className="app-toast-spinner"/>}{toast.text}</div>)}</div>}
      <div className={`queue-modal-overlay ${queueOpen ? "is-open" : ""}`} data-section-slide={sectionSlideDirection("queue")} aria-hidden={!queueOpen} inert={!queueOpen} onClick={e => { if (e.target === e.currentTarget) setQueueOpen(false); }}>
        <section id="song-queue" className="queue-modal" role={panelsBelowNavigation ? "region" : "dialog"} aria-modal={panelsBelowNavigation ? undefined : true} aria-label="Song queue">
          <header className="queue-modal-header">
            <h2>Queue <span>{songQueue.length}</span></h2>
            <div className="queue-header-actions">
              <button type="button" className="queue-clear" disabled={songQueue.length === 0} onClick={() => setSongQueue([])}><Icon name="trash-2" /> Clear Queue</button>
              <button data-icon-only type="button" className="queue-close" aria-label="Close queue" onClick={() => setQueueOpen(false)}><Icon name="x" /></button>
            </div>
          </header>
          <div ref={queueListRef} className="queue-track-list" onPointerMove={e => moveQueueDragAt(e.clientY)} onPointerUp={finishQueueDrag} onPointerCancel={finishQueueDrag}>
            {queueContentVisible && songQueue.map((path, index) => {
              const song = songsByPath.get(path);
              const title = song?.title || path.split(/[\\/]/).pop() || path;
              return <div className={`queue-track ${draggingQueueIndex === index ? "is-dragging" : ""}`} key={`${path}-${index}`}>
                <button data-icon-only type="button" className="queue-drag-handle" aria-label={`Drag ${title}`} onPointerDown={e => beginQueueDrag(index, e)} onPointerMove={e => moveQueueDragAt(e.clientY)} onPointerUp={finishQueueDrag}><Icon name="grip-vertical" /></button>
                <span className="queue-track-number">{String(index + 1).padStart(2,"0")}</span>
                <span className="queue-track-title" title={title}>{title}</span>
                <button data-icon-only type="button" className="queue-remove" aria-label={`Remove ${title} from queue`} onClick={() => setSongQueue(current => current.filter((_, i) => i !== index))}><Icon name="x" /></button>
              </div>;
            })}
            {songQueue.length === 0 && <div className="queue-empty">Your temporary queue is empty.</div>}
          </div>
        </section>
      </div>

      <button className={`mobile-drawer-scrim ${drawerScrim ? "is-visible" : ""}`} data-drawer={drawerScrim ?? undefined} aria-label="Close menu" aria-hidden={!drawerScrim} tabIndex={drawerScrim ? 0 : -1} onClick={() => setMobileDrawer(null)} />
      <section id="player-controls-panel" className={`mobile-controls-panel ${mobileDrawer === "controls" || runningSectionSlide?.from === "controls" ? "mobile-drawer-visible" : ""}`} data-section-slide={sectionSlideDirection("controls")} aria-labelledby="player-controls-title" inert={mobileDrawer !== "controls"}>
        <header className="mobile-panel-heading">
          <h2 id="player-controls-title">Player Controls</h2>
          <button data-icon-only={isLandscape ? true : undefined} type="button" className="btn player-controls-preferences"
            aria-label="Preferences" onClick={() => { setMobileDrawer(null); setPreferencesOpen(true); }}>
            <Icon name="settings" />{!isLandscape && "Preferences"}
          </button>
        </header>
        <div className="player-control-groups">
          <section className="player-control-group" aria-labelledby="player-control-playback">
            <h3 id="player-control-playback">Playback</h3>
            <label className="mobile-control-slider" style={{ "--control-progress": `${Math.min(100, (lyrics.currentSeconds / seekMax) * 100)}%` } as CSSProperties}>Position {playbackTime}{playbackPosition}</label>
            <div className="player-control-steppers">
              <div className="player-control-stepper" role="group" aria-label="Tempo"><span>Tempo <small>BPM</small></span>{tempoStepper}</div>
              <div className="player-control-stepper" role="group" aria-label="Key"><span>Key</span>{transposeStepper}</div>
              {panicInPlayerControls && <button type="button" className="panic-button player-control-panic"
                onClick={() => void panicMidi()} title="Panic MIDI (Ctrl+P)">Panic</button>}
            </div>
          </section>
          <section className="player-control-group" aria-labelledby="player-control-audio">
            <h3 id="player-control-audio">Audio</h3>
            <label className="mobile-control-slider" style={{ "--control-progress": `${masterVolume / 3}%` } as CSSProperties}>Master volume <b>{masterVolume}%</b>{masterVolumeSlider}</label>
            {advancedAudio && <label className="mobile-control-slider" style={{ "--control-progress": `${((outputGainDb + 12) / 24) * 100}%` } as CSSProperties}>Output gain {outputGainReadout}{outputGainSlider}</label>}
          </section>
          {advancedAudio && !isLandscape && <section className="player-control-group portrait-metronome" aria-labelledby="player-control-metronome">
            <div className="player-control-metronome-heading">
              <div>
                <h3 id="player-control-metronome">Metronome</h3>
                {!monitorDeviceId && <small>Select a Monitor output in Preferences.</small>}
              </div>
              {metronomeControl}
            </div>
          </section>}
        </div>
      </section>
      {!desktopLayout && <footer className="status-console" role="status" aria-live="polite">
        <div className="system-brand-lockup"><img className="brand-mark app-logo" src={logo} alt="" /><strong>GNSynth</strong></div>
        <div className="system-message-area">
          <span className="system-message-text" title={engineError || message}>{engineError || message}</span>
          {bottomDockSliders}
        </div>
      </footer>}
      {playlistContext && <>
        <div className="playlist-context-dismiss" onClick={() => setPlaylistContext(null)} onContextMenu={e => {e.preventDefault();setPlaylistContext(null);}} />
        <div className="playlist-context-menu" style={{left:playlistContext.x,top:playlistContext.y}} role="menu">
          <button role="menuitem" onClick={() => { const path=playlistContext.path; setPlaylistContext(null); void removeFromPlaylist(path); }}>Remove from this playlist</button>
          <div className="playlist-context-label">MOVE TO PLAYLIST</div>
          {playlists.filter(item => item.id !== selectedPlaylist).map(item => <button role="menuitem" key={item.id} onClick={() => { const path=playlistContext.path; setPlaylistContext(null); void moveSongToPlaylist(path,item.id); }}>{item.name}</button>)}
          {playlists.length < 2 && <small>Create another playlist to move songs between playlists.</small>}
        </div>
      </>}
      {namePromptOpen && !startupSplashVisible &&
        <UserNamePrompt onSave={saveUserName} onSkip={() => setNamePromptOpen(false)} />}
      {updateDownloadControls && (!preferencesOpen || preferencesTab !== "general") &&
        <aside className="update-download-banner" aria-label="App update">{updateDownloadControls}</aside>}
      {eqChannelIndex !== null && eqChannel && <dialog ref={eqDialogRef} className="preferences-qr-dialog channel-eq-dialog"
        aria-labelledby="channel-eq-title" onClose={() => setEqChannelIndex(null)}
        onCancel={event => { event.preventDefault(); closeChannelEq(); }}
        onKeyDown={event => { if (event.key === "Escape") event.stopPropagation(); }}
        onClick={event => { if (event.target === event.currentTarget) closeChannelEq(); }}>
        <div className="channel-eq-panel">
          <header className="channel-eq-header">
            <h2 id="channel-eq-title">Channel {String(eqChannel.channel + 1).padStart(2, "0")} EQ</h2>
            <button type="button" className="btn channel-eq-close" data-icon-only aria-label="Close EQ settings"
              onClick={closeChannelEq}><Icon name="x" /></button>
          </header>
          <div className="channel-eq-meter-panel">
            <ChannelPeakMeters channel={eqChannel.channel} advanced={advancedAudio} mainMuted={eqMainMuted} labelled />
          </div>
          <div className="channel-eq-bands">
            {channelEqBands.map((band, bandIndex) => <EqKnob disabled={mixerLocked} key={band} band={band} gain={eqChannel.eq[bandIndex]}
              onChange={value => setChannels(current => {
                const channel = current[eqChannelIndex];
                if (channel.eq[bandIndex] === value) return current;
                const eq: ChannelEqGains = [...channel.eq];
                eq[bandIndex] = value;
                return current.map((item, index) => index === eqChannelIndex ? { ...item, eq } : item);
              })} />)}
          </div>
          <footer className="channel-eq-footer">
            <div className="channel-eq-output-actions" role="group" aria-label="Channel playback">
              <button type="button" disabled={mixerLocked} className="btn channel-eq-mute" aria-pressed={eqChannel.muted}
                onClick={() => updateChannel(eqChannelIndex, { muted: !eqChannel.muted })}>Mute</button>
              <button type="button" disabled={mixerLocked} className="btn channel-eq-solo" aria-pressed={eqChannel.solo}
                onClick={() => updateChannel(eqChannelIndex, { solo: !eqChannel.solo })}>Solo</button>
            </div>
            <button type="button" className="btn" disabled={mixerLocked || eqChannel.eq.every(gain => gain === 0)}
              onClick={() => updateChannel(eqChannelIndex, { eq: [0, 0, 0] })}>Reset EQ</button>
          </footer>
        </div>
      </dialog>}
      <dialog id="metronome-settings" ref={metronomeSettingsRef} className="preferences-qr-dialog metronome-settings-dialog motion-dialog"
        aria-labelledby="metronome-settings-title">
        <div className="preferences-qr-content">
          <header>
            <h2 id="metronome-settings-title">Metronome Settings</h2>
            <button type="button" className="btn" data-icon-only aria-label="Close metronome settings"
              onClick={() => metronomeSettingsRef.current?.close()}><Icon name="x" /></button>
          </header>
          <label className="metronome-level-setting">
            <span>Click level <b>{metronomeVolume}%</b></span>
            <GuardedRange aria-label="Click level" min={0} max={100} value={metronomeVolume}
              onValueChange={setMetronomeVolume} />
          </label>
        </div>
      </dialog>
      <dialog ref={audioRefreshDialogRef} className="preferences-qr-dialog motion-dialog" aria-labelledby="audio-refresh-title" onCancel={event => event.preventDefault()}>
        <div className="audio-refresh-status" role="status">
          <span className="app-toast-spinner" aria-hidden="true" />
          <strong id="audio-refresh-title">Refreshing audio devices…</strong>
        </div>
      </dialog>
      <dialog ref={fileOperationDialogRef} className="preferences-qr-dialog motion-dialog" aria-labelledby="file-operation-title" onCancel={event => event.preventDefault()}>
        <div className="audio-refresh-status" role="status">
          <span className="app-toast-spinner" aria-hidden="true" />
          <strong id="file-operation-title">{fileOperationTitle}</strong>
        </div>
      </dialog>
      {preferencesQr && <PreferencesQrDialog qr={preferencesQr} onClose={() => setPreferencesQr(null)} />}
      {confirmDialog && <div key={confirmDialog.title} ref={confirmOverlayRef} className="confirm-overlay" role="presentation"
        onKeyDown={event => {
          if (event.key !== "Escape") return;
          event.preventDefault();
          event.stopPropagation();
          dismissConfirmation();
        }}>
        <section className="confirm-dialog" role="alertdialog" aria-modal="true" aria-labelledby="confirm-title">
          <div className="confirm-dialog-kicker">PLEASE CONFIRM</div><h2 id="confirm-title">{confirmDialog.title}</h2><p>{confirmDialog.message}</p>
          <div className="confirm-dialog-actions"><button type="button" className="btn" autoFocus onClick={() => dismissConfirmation()}>{confirmDialog.accessId ? "DECLINE" : "CANCEL"}</button><button type="button" className="btn btn-danger" onClick={() => dismissConfirmation(true)}>{confirmDialog.confirmLabel || "CONFIRM"}</button></div>
        </section>
      </div>}
    </main>
  );
}
