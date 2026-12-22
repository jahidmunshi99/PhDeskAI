// Microphone recording for voice input. The audio is converted here to what whisper expects
// (16 kHz, mono, 16-bit WAV) and handed to Rust as raw bytes; nothing leaves the computer.

export interface Recorder {
  stop: () => Promise<Uint8Array>;
  cancel: () => void;
}

export async function startRecording(): Promise<Recorder> {
  const stream = await navigator.mediaDevices.getUserMedia({ audio: { channelCount: 1, echoCancellation: true, noiseSuppression: true } });
  const rec = new MediaRecorder(stream);
  const chunks: Blob[] = [];
  rec.ondataavailable = (e) => e.data.size && chunks.push(e.data);
  rec.start(250);
  const release = () => stream.getTracks().forEach((t) => t.stop());
  return {
    cancel: () => {
      try {
        rec.stop();
      } catch {
        /* already stopped */
      }
      release();
    },
    stop: () =>
      new Promise<Uint8Array>((resolve, reject) => {
        rec.onstop = async () => {
          release();
          try {
            resolve(await toWav16k(new Blob(chunks, { type: rec.mimeType })));
          } catch (e) {
            reject(e);
          }
        };
        rec.stop();
      }),
  };
}

async function toWav16k(blob: Blob): Promise<Uint8Array> {
  const buf = await blob.arrayBuffer();
  const ctx = new AudioContext();
  let decoded: AudioBuffer;
  try {
    decoded = await ctx.decodeAudioData(buf);
  } finally {
    void ctx.close();
  }
  const rate = 16000;
  const frames = Math.max(1, Math.ceil(decoded.duration * rate));
  const off = new OfflineAudioContext(1, frames, rate);
  const src = off.createBufferSource();
  src.buffer = decoded;
  src.connect(off.destination);
  src.start();
  const pcm = (await off.startRendering()).getChannelData(0);
  const out = new DataView(new ArrayBuffer(44 + pcm.length * 2));
  const str = (o: number, s: string) => [...s].forEach((c, i) => out.setUint8(o + i, c.charCodeAt(0)));
  str(0, "RIFF");
  out.setUint32(4, 36 + pcm.length * 2, true);
  str(8, "WAVE");
  str(12, "fmt ");
  out.setUint32(16, 16, true);
  out.setUint16(20, 1, true); // PCM
  out.setUint16(22, 1, true); // mono
  out.setUint32(24, rate, true);
  out.setUint32(28, rate * 2, true);
  out.setUint16(32, 2, true);
  out.setUint16(34, 16, true);
  str(36, "data");
  out.setUint32(40, pcm.length * 2, true);
  for (let i = 0; i < pcm.length; i++) {
    const v = Math.max(-1, Math.min(1, pcm[i]!));
    out.setInt16(44 + i * 2, v < 0 ? v * 0x8000 : v * 0x7fff, true);
  }
  return new Uint8Array(out.buffer);
}

const VOICE_OFF = "phdeskai.voiceOff";
/** Settings › General › Voice: whether the microphone button shows (on unless switched off). */
export const voiceOn = () => localStorage.getItem(VOICE_OFF) !== "1";
export function setVoiceOn(on: boolean) {
  if (on) localStorage.removeItem(VOICE_OFF);
  else localStorage.setItem(VOICE_OFF, "1");
  window.dispatchEvent(new Event("phdeskai-voice-changed"));
}
