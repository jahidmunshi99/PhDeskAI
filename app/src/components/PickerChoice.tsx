/** "Show in the model picker: all models / only these", for one provider (built-in files, an AI CLI, a connection). */
export function PickerChoice({ items, only, onChange, disabled, prefer }: { items: { id: string; label: string }[]; only: string[] | null; onChange: (only: string[] | null) => void; disabled?: boolean; prefer?: string }) {
  // Chosen models the provider no longer lists stay visible (and can be unticked).
  const all = [...items, ...(only ?? []).filter((id) => !items.some((i) => i.id === id)).map((id) => ({ id, label: id }))];
  const toggle = (id: string, on: boolean) => {
    const cur = only ?? [];
    onChange(on ? [...cur.filter((x) => x !== id), id] : cur.filter((x) => x !== id));
  };
  return (
    <div className="picker-choice">
      <span className="small">Show in the model picker</span>
      <div className="seg seg-sm" role="radiogroup" aria-label="Models shown in the picker">
        <button disabled={disabled} className={only === null ? "on" : ""} onClick={() => onChange(null)}>
          All models
        </button>
        <button disabled={disabled || !all.length} className={only !== null ? "on" : ""} onClick={() => only === null && onChange(prefer && all.some((i) => i.id === prefer) ? [prefer] : all.slice(0, 1).map((i) => i.id))}>
          Only these
        </button>
      </div>
      {only !== null && (
        <div className="picker-list">
          {all.map((i) => (
            <label key={i.id} className="check small" title={i.id}>
              <input type="checkbox" disabled={disabled} checked={only.includes(i.id)} onChange={(e) => toggle(i.id, e.target.checked)} />
              <span className="picker-name">{i.label}</span>
            </label>
          ))}
          {!all.length && <span className="muted small">No models listed yet.</span>}
        </div>
      )}
    </div>
  );
}
