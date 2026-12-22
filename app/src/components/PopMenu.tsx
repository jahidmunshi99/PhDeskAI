import { useEffect, useRef, useState, type ReactNode } from "react";
import { Check } from "lucide-react";

export interface MenuItem {
  key: string;
  label: string;
  desc?: string;
  icon?: ReactNode;
  kbd?: string;
  checked?: boolean;
  disabled?: boolean;
  /** A row with an on/off switch: picking it keeps the menu open. */
  toggle?: boolean;
  onPick: () => void;
}

/** A thin line between rows, with an optional small heading under it. */
export interface MenuBreak {
  key: string;
  sep: true;
  heading?: string;
}

interface Props {
  /** The trigger's content. */
  trigger: ReactNode;
  triggerClass?: string;
  title?: string;
  label: string;
  heading?: string;
  items: (MenuItem | MenuBreak)[] | (() => (MenuItem | MenuBreak)[]);
  /** Extra content under the items (e.g. a usage line). */
  footer?: ReactNode;
  disabled?: boolean;
  align?: "left" | "right";
  onOpen?: () => void;
}

/** A small menu that opens upwards from its button (the composer sits at the bottom of the window), or downwards
 *  where there is more room below. */
export function PopMenu({ trigger, triggerClass, title, label, heading, items, footer, disabled, align = "left", onOpen }: Props) {
  const [open, setOpen] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const [place, setPlace] = useState({ down: false, room: 400 });

  useEffect(() => {
    if (!open) return;
    const away = (e: MouseEvent) => {
      if (box.current && !box.current.contains(e.target as Node)) setOpen(false);
    };
    const esc = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation(); // closing the menu must not also stop the answer
        setOpen(false);
      }
    };
    document.addEventListener("mousedown", away);
    window.addEventListener("keydown", esc, true);
    return () => {
      document.removeEventListener("mousedown", away);
      window.removeEventListener("keydown", esc, true);
    };
  }, [open]);

  const list = open ? (typeof items === "function" ? items() : items) : [];
  return (
    <div className="pop" ref={box}>
      <button
        type="button"
        className={triggerClass ?? "pill-btn"}
        title={title}
        aria-label={label}
        aria-haspopup="menu"
        aria-expanded={open}
        disabled={disabled}
        onClick={() => {
          if (!open) {
            onOpen?.();
            const r = box.current?.getBoundingClientRect();
            if (r) {
              const above = r.top - 16;
              const below = window.innerHeight - r.bottom - 16;
              const down = above < 420 && below > above;
              setPlace({ down, room: Math.max(160, down ? below : above) });
            }
          }
          setOpen(!open);
        }}
      >
        {trigger}
      </button>
      {open && (
        <div className={`pop-menu ${align}${place.down ? " down" : ""}`} role="menu" aria-label={label} style={{ maxHeight: `min(${place.room}px, 70vh)` }}>
          {heading && <div className="pop-heading">{heading}</div>}
          {list.map((it) => ("sep" in it ? (
            <div key={it.key}>
              <div className="pop-sep" role="separator" />
              {it.heading && <div className="pop-heading">{it.heading}</div>}
            </div>
          ) : (
            <button
              key={it.key}
              role={it.toggle ? "menuitemcheckbox" : "menuitemradio"}
              aria-checked={!!it.checked}
              className="pop-item"
              disabled={it.disabled}
              onClick={() => {
                if (!it.toggle) setOpen(false);
                it.onPick();
              }}
            >
              {it.icon && <span className="pop-icon">{it.icon}</span>}
              <span className="pop-text">
                <span className="pop-label">{it.label}</span>
                {it.desc && <span className="pop-desc">{it.desc}</span>}
              </span>
              {it.kbd && <kbd className="pop-kbd">{it.kbd}</kbd>}
              {it.toggle ? (
                <span className={`switch ${it.checked ? "on" : ""}`} aria-hidden>
                  <span />
                </span>
              ) : (
                it.checked && <Check size={16} className="pop-check" />
              )}
            </button>
          )))}
          {footer}
        </div>
      )}
    </div>
  );
}
