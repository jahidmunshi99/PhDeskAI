import { useEffect, useState } from "react";
import { Trash2 } from "lucide-react";
import { api } from "../lib/api";

/** Settings › Internet: sites allowed for every chat ("Allow always" on a page-read card), each removable. */
export function WebAlways({ onError }: { onError: (e: string) => void }) {
  const [list, setList] = useState<string[] | null>(null);
  useEffect(() => {
    api.webAlwaysList().then(setList, (e) => onError(String(e)));
  }, [onError]);
  if (!list || list.length === 0) return null;
  return (
    <div className="web-always">
      <h4 className="small">Sites allowed in every chat</h4>
      <div className="learned-list" role="list" aria-label="Sites allowed in every chat">
        {list.map((o) => (
          <div className="web-always-row" role="listitem" key={o}>
            <code title={o}>{o}</code>
            <button
              type="button"
              className="icon-btn sm"
              aria-label={`Remove ${o}`}
              title="Remove (it asks again)"
              onClick={() => api.webAlwaysRemove(o).then(setList, (e) => onError(String(e)))}
            >
              <Trash2 size={14} />
            </button>
          </div>
        ))}
      </div>
    </div>
  );
}
