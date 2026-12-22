import { createContext, useContext } from "react";
import type { McpServer } from "../lib/types";
import { entryFor } from "../lib/catalog";

/** The user's connectors, for the tiles beside chat steps and approval cards. */
export const ConnectorsContext = createContext<McpServer[]>([]);

/** The letter tile of a service. One that is not ready-made gets its first letter on grey. */
export function ConnectorTile({ name, url, size = 22 }: { name: string; url: string; size?: number }) {
  const e = entryFor(url);
  const mark = e?.mark ?? ([...name.trim()][0] ?? "?").toUpperCase();
  return (
    <span className="ctile" aria-hidden style={{ width: size, height: size, borderRadius: Math.round(size * 0.26), fontSize: Math.round(size * 0.38), background: e?.color ?? "#5b6470" }}>
      {mark}
    </span>
  );
}

/** The tile of the connector with this name (how steps and cards name it). */
export function TileByName({ name, size }: { name: string; size?: number }) {
  const s = useContext(ConnectorsContext).find((c) => c.name === name);
  return <ConnectorTile name={name} url={s?.url ?? ""} size={size} />;
}

export function Switch({ on, label, disabled, title, onChange }: { on: boolean; label: string; disabled?: boolean; title?: string; onChange: (on: boolean) => void }) {
  return (
    <button type="button" role="switch" aria-checked={on} aria-label={label} title={title} className={`switch ${on ? "on" : ""}`} disabled={disabled} onClick={() => onChange(!on)}>
      <span />
    </button>
  );
}
