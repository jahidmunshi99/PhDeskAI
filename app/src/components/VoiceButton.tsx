import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { Download, Loader2, Mic, Square, X } from "lucide-react";
import { api, errText } from "../lib/api";
import { onThisComputer } from "../lib/platform";
import { startRecording, voiceOn, type Recorder } from "../lib/voice";

type Phase = "idle" | "recording" | "transcribing";
type Stage = "download" | "convert" | "shrink" | "check";
const STAGE: Record<Stage, string> = {
  download: "Downloading the Bangla model from its authors…",
  convert: `Converting it ${onThisComputer}…`,
  shrink: "Shrinking it…",
  check: "Checking it…",
};
const NOT_NOW = "phdeskai.bnOfferNotNow";

/** The microphone, unless switched off (Settings › General › Voice). */
export function VoiceButton(p: { onText: (t: string) => void; onError: (msg: string) => void }) {
  const [on, setOn] = useState(voiceOn);
  useEffect(() => {
    const read = () => setOn(voiceOn());
    window.addEventListener("phdeskai-voice-changed", read);
    return () => window.removeEventListener("phdeskai-voice-changed", read);
  }, []);
  return on ? <Mike {...p} /> : null;
}

/** Microphone button: click to talk, click again to turn the speech into text in the message box. */
function Mike({ onText, onError }: { onText: (t: string) => void; onError: (msg: string) => void }) {
  const [phase, setPhase] = useState<Phase>("idle");
  const [secs, setSecs] = useState(0);
  const [offer, setOffer] = useState<{ size: number } | null>(null);
  const [dl, setDl] = useState<[number, number] | null>(null);
  // The Bangla model offer: shown when বাংলা is chosen, or the first time Auto hears Bangla.
  const [bn, setBn] = useState<{ size: number; afterText?: boolean } | null>(null);
  const [bnProg, setBnProg] = useState<[Stage, number, number] | null>(null);
  const rec = useRef<Recorder | null>(null);

  useEffect(() => {
    const un = listen<[number, number]>("voice-download", (e) => setDl(e.payload));
    const un2 = listen<[Stage, number, number]>("voice-bangla", (e) => setBnProg(e.payload));
    return () => {
      void un.then((f) => f());
      void un2.then((f) => f());
      rec.current?.cancel();
    };
  }, []);

  useEffect(() => {
    if (phase !== "recording") return;
    setSecs(0);
    const t = setInterval(() => setSecs((s) => s + 1), 1000);
    return () => clearInterval(t);
  }, [phase]);

  async function click() {
    if (phase === "recording") {
      const r = rec.current;
      rec.current = null;
      if (!r) return;
      setPhase("transcribing");
      try {
        const wav = await r.stop();
        const heard = await api.transcribe(wav);
        const text = heard.text.trim();
        if (text) onText(text);
        else onError("No speech was heard. Check the microphone and try again.");
        if (heard.bangla && localStorage.getItem(NOT_NOW) !== "1") {
          const st = await api.voiceStatus();
          if (!st.bn_ready) setBn({ size: st.bn_size, afterText: true });
        }
      } catch (e) {
        onError(errText(e));
      } finally {
        setPhase("idle");
      }
      return;
    }
    if (phase !== "idle") return;
    try {
      const st = await api.voiceStatus();
      if (st.lang === "bn" && !st.bn_ready) {
        setBn({ size: st.bn_size });
        if (st.bn_downloading) setBnProg(["download", 0, st.bn_size]);
        return;
      }
      if (st.lang !== "bn" && !st.ready) {
        setOffer({ size: st.size });
        if (st.downloading) setDl([0, st.size]);
        return;
      }
      rec.current = await startRecording();
      setPhase("recording");
    } catch (e) {
      onError(/denied|not allowed|permission/i.test(errText(e)) ? "PhDeskAI may not use the microphone. Allow it in System Settings › Privacy & Security › Microphone." : errText(e));
    }
  }

  async function download() {
    setDl([0, offer?.size ?? 1]);
    try {
      await api.downloadVoiceModel();
      setOffer(null);
      setDl(null);
      void click();
    } catch (e) {
      setDl(null);
      // Stopped on purpose: not an error (it resumes on the next Download).
      if (!/download stopped/.test(errText(e))) onError(errText(e));
    }
  }

  async function prepareBangla() {
    setBnProg(["download", 0, bn?.size ?? 1]);
    try {
      await api.downloadBanglaModel();
      const after = bn?.afterText;
      setBn(null);
      setBnProg(null);
      if (!after) void click();
    } catch (e) {
      setBnProg(null);
      if (!/download stopped|^stopped/.test(errText(e))) onError(errText(e));
    }
  }

  const mb = (n: number) => `${Math.round(n / 1e6)} MB`;
  const gb = (n: number) => `${(n / 1e9).toFixed(1)} GB`;
  return (
    <>
      <button
        className={`icon-btn ${phase === "recording" ? "mic-live" : ""}`}
        title={phase === "recording" ? "Stop and turn into text" : phase === "transcribing" ? "Turning speech into text…" : "Voice input"}
        aria-label={phase === "recording" ? "Stop recording" : "Voice input"}
        disabled={phase === "transcribing"}
        onClick={() => void click()}
      >
        {phase === "recording" ? <Square size={13} fill="currentColor" /> : phase === "transcribing" ? <Loader2 size={17} className="spin" /> : <Mic size={17} />}
      </button>
      {phase === "recording" && (
        <span className="small mic-time" aria-live="polite">
          {Math.floor(secs / 60)}:{String(secs % 60).padStart(2, "0")}
        </span>
      )}
      {bn && !offer && (
        <div className="voice-offer" role="dialog" aria-label="Bangla voice setup">
          <div className="row">
            <Mic size={16} />
            <strong className="grow">বাংলা voice</strong>
            <button className="icon-btn sm" aria-label="Close" onClick={() => (bnProg ? void api.cancelBanglaDownload() : setBn(null))}>
              <X size={14} />
            </button>
          </div>
          {bnProg ? (
            <>
              <p className="small muted">
                {STAGE[bnProg[0]]}
                {bnProg[0] === "download" ? ` ${gb(bnProg[1])} of ${gb(bnProg[2])}` : ""}
              </p>
              {bnProg[0] === "download" ? <progress max={bnProg[2]} value={bnProg[1]} /> : <progress />}
              <button className="btn sm" onClick={() => void api.cancelBanglaDownload()}>
                Stop (resumes later)
              </button>
            </>
          ) : (
            <>
              <p className="small muted">
                {bn.afterText ? "That sounded like Bangla. " : ""}A Bangla-trained speech model understands Bangla far better. PhDeskAI downloads it from its
                authors (Bengali.AI, {gb(bn.size)}, one time), converts it {onThisComputer} to about 0.5 GB and deletes the original.
              </p>
              <div className="row">
                <button className="btn primary sm" onClick={() => void prepareBangla()}>
                  <Download size={14} /> Get Bangla voice
                </button>
                {bn.afterText && (
                  <button
                    className="btn sm"
                    onClick={() => {
                      localStorage.setItem(NOT_NOW, "1");
                      setBn(null);
                    }}
                  >
                    Not now
                  </button>
                )}
              </div>
            </>
          )}
        </div>
      )}
      {offer && (
        <div className="voice-offer" role="dialog" aria-label="Voice input setup">
          <div className="row">
            <Mic size={16} />
            <strong className="grow">Voice input</strong>
            <button className="icon-btn sm" aria-label="Close" onClick={() => (dl ? void api.cancelVoiceDownload() : setOffer(null))}>
              <X size={14} />
            </button>
          </div>
          {dl ? (
            <>
              <p className="small muted">Downloading the speech model… {mb(dl[0])} of {mb(dl[1])}</p>
              <progress max={dl[1]} value={dl[0]} />
              <button className="btn sm" onClick={() => void api.cancelVoiceDownload()}>
                Stop (resumes later)
              </button>
            </>
          ) : (
            <>
              <p className="small muted">Voice works offline on this computer. It needs a one-time download of the speech model ({mb(offer.size)}).</p>
              <button className="btn primary sm" onClick={() => void download()}>
                <Download size={14} /> Download
              </button>
            </>
          )}
        </div>
      )}
    </>
  );
}
