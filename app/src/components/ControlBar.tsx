import { Monitor } from "lucide-react";

/** Shown while PhDeskAI acts in another Mac app (a mac_* action is running): which app, and Stop. */
export function ControlBar({ app, onStop }: { app: string; onStop: () => void }) {
  return (
    <div className="control-bar" role="status" aria-live="polite">
      <Monitor size={15} aria-hidden />
      <span className="grow min0 control-bar-text">PhDeskAI is controlling {app}</span>
      <button className="btn sm danger" onClick={onStop}>
        Stop
      </button>
    </div>
  );
}
