import { useEffect, useState } from "react";
import { api, errText } from "../lib/api";
import type { PictureChoices } from "../lib/types";

/** Settings › Pictures: where /image, picture chats and the AI's make_image get their pictures. */
export function PicturesSection() {
  const [d, setD] = useState<PictureChoices | null>(null);
  const [err, setErr] = useState("");

  const load = () =>
    api
      .pictureSources()
      .then(setD)
      .catch((e) => setErr(errText(e)));
  useEffect(() => {
    void load();
  }, []);

  async function pick(value: string) {
    setErr("");
    try {
      await api.setPictureSource(value);
      await load();
      window.dispatchEvent(new Event("phdeskai-pictures-changed"));
    } catch (e) {
      setErr(errText(e));
    }
  }

  if (!d) return err ? <p className="small error">{err}</p> : null;
  return (
    <div className="pictures-section">
      <div className="small muted">Make pictures with</div>
      <div className="pictures-choices" role="radiogroup" aria-label="Make pictures with">
        {d.choices.map((c) => (
          <label key={c.value} className={`pictures-choice${c.available ? "" : " off"}`}>
            <input type="radio" name="picture-source" checked={d.current === c.value} disabled={!c.available && d.current !== c.value} onChange={() => void pick(c.value)} />
            <span className="pictures-choice-text">
              <span>{c.label}</span>
              <span className="small muted">{c.detail}</span>
            </span>
          </label>
        ))}
      </div>
      <p className="small muted">
        {d.now ? `Pictures are made now by: ${d.now}.` : "Nothing can make pictures yet: download the image model, or add an API connection that has an image model (OpenAI, Gemini)."}
      </p>
      {err && <p className="small error">{err}</p>}
    </div>
  );
}
