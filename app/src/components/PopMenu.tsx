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
  onPick: () => void;
}

interface Props {
  /** The trigger's content. */
  trigger: ReactNode;
  triggerClass?: string;
  title?: string;
  label: string;
  heading?: string;
  items: MenuItem[] | (() => MenuItem[]);
  /** Extra content under the items (e.g. a usage line). */
  footer?: ReactNode;
  disabled?: boolean;
  align?: "left" | "right";
  onOpen?: () => void;
}

/** A small menu that opens upwards from its button (the composer sits at the bottom of the window). */
export function PopMenu({ trigger, triggerClass, title, label, heading, items, footer, disabled, align = "left", onOpen }: Props) {
  const [open, setOpen] = useState(false);
  const box = useRef<HTMLDivElement>(null);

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
          if (!open) onOpen?.();
          setOpen(!open);
        }}
      >
        {trigger}
      </button>
      {open && (
        <div className={`pop-menu ${align}`} role="menu" aria-label={label}>
          {heading && <div className="pop-heading">{heading}</div>}
          {list.map((it) => (
            <button
              key={it.key}
              role="menuitemradio"
              aria-checked={!!it.checked}
              className="pop-item"
              disabled={it.disabled}
              onClick={() => {
                setOpen(false);
                it.onPick();
              }}
            >
              {it.icon && <span className="pop-icon">{it.icon}</span>}
              <span className="pop-text">
                <span className="pop-label">{it.label}</span>
                {it.desc && <span className="pop-desc">{it.desc}</span>}
              </span>
              {it.kbd && <kbd className="pop-kbd">{it.kbd}</kbd>}
              {it.checked && <Check size={16} className="pop-check" />}
            </button>
          ))}
          {footer}
        </div>
      )}
    </div>
  );
}
