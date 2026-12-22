import type { ReactNode } from "react";
import { CodeXml, FolderOpen, Image as ImageIcon, PenLine } from "lucide-react";
import type { McpServer, Project } from "../lib/types";
import { ConnectorTile } from "./ConnectorTile";
import { PopMenu } from "./PopMenu";

/** "Good evening, Asha": by the clock of this computer. */
export function greeting(name: string, hour = new Date().getHours()): string {
  const part = hour < 5 ? "night" : hour < 12 ? "morning" : hour < 17 ? "afternoon" : "evening";
  const hello = part === "night" ? "Hello" : `Good ${part}`;
  return name ? `${hello}, ${name}` : hello;
}

/** The start screen: write at once, or pick a project, a picture or a folder. */
export function Home({ name, composer, on, projects, onConnectors, onProject, onWrite, onPicture, onFolder, footer }: { name: string; composer: ReactNode; /** Connectors on for the new chat. */ on: McpServer[]; /** Most recently used first. */ projects: Project[]; onConnectors: () => void; onProject: (id: string) => void; onWrite: () => void; onPicture: () => void; onFolder: () => void; footer?: ReactNode }) {
  return (
    <div className="home">
      <div className="home-inner">
        <h1>{greeting(name)}</h1>
        {composer}
        <div className="home-conn">
          {on.length > 0 && (
            <span className="tile-stack">
              {on.slice(0, 5).map((s) => (
                <ConnectorTile key={s.id} name={s.name} url={s.url} size={24} />
              ))}
            </span>
          )}
          <span className="grow">{on.length ? `${on.length} connector${on.length === 1 ? "" : "s"} on for this chat` : "Connect GitHub, Gmail and other apps"}</span>
          <button className="text-btn" onClick={onConnectors}>
            {on.length ? "Add more" : "Connect"}
          </button>
        </div>
        <div className="home-chips">
          <PopMenu
            label="Code in a project"
            heading="Code in a project"
            triggerClass="home-chip"
            trigger={
              <>
                <CodeXml size={15} /> Code in a project
              </>
            }
            items={() => [
              ...projects.slice(0, 8).map((p) => ({ key: p.id, label: p.name, desc: p.path, onPick: () => onProject(p.id) })),
              { key: "__open", label: "Open another folder…", icon: <FolderOpen size={16} />, onPick: onFolder },
            ]}
          />
          <button className="home-chip" onClick={onWrite}>
            <PenLine size={15} /> Write
          </button>
          <button className="home-chip" onClick={onPicture}>
            <ImageIcon size={15} /> Make a picture
          </button>
          <button className="home-chip" onClick={onFolder}>
            <FolderOpen size={15} /> Open a folder
          </button>
        </div>
        {footer}
      </div>
    </div>
  );
}
