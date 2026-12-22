import type { ReactNode } from "react";
import { ChevronDown, Folder, FolderOpen, Image as ImageIcon, PenLine } from "lucide-react";
import type { McpServer, Project } from "../lib/types";
import { ConnectorTile } from "./ConnectorTile";
import { PopMenu } from "./PopMenu";

/** "Good evening, Asha": by the clock of this computer. */
export function greeting(name: string, hour = new Date().getHours()): string {
  const part = hour < 5 ? "night" : hour < 12 ? "morning" : hour < 17 ? "afternoon" : "evening";
  const hello = part === "night" ? "Hello" : `Good ${part}`;
  return name ? `${hello}, ${name}` : hello;
}

/** Chat's start screen: write at once, or make a picture. */
export function Home({ name, composer, on, onConnectors, onWrite, onPicture, footer }: { name: string; composer: ReactNode; /** Connectors on for the new chat. */ on: McpServer[]; onConnectors: () => void; onWrite: () => void; onPicture: () => void; footer?: ReactNode }) {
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
          <button className="home-chip" onClick={onWrite}>
            <PenLine size={15} /> Write
          </button>
          <button className="home-chip" onClick={onPicture}>
            <ImageIcon size={15} /> Make a picture
          </button>
        </div>
        {footer}
      </div>
    </div>
  );
}

/** In the message box of Code's start screen: the project the new chat works in. */
export function ProjectChip({ projects, current, onPick, onFolder }: { projects: Project[]; current: Project; onPick: (id: string) => void; onFolder: () => void }) {
  return (
    <PopMenu
      label={`Project: ${current.name}`}
      title={current.path}
      heading="Work in"
      triggerClass="project-chip"
      trigger={
        <>
          <Folder size={14} /> <span className="project-chip-name">{current.name}</span> <ChevronDown size={13} />
        </>
      }
      items={() => [
        ...projects.slice(0, 12).map((p) => ({ key: p.id, label: p.name, desc: p.path, checked: p.id === current.id, onPick: () => onPick(p.id) })),
        { key: "__open", label: "Open another folder…", icon: <FolderOpen size={16} />, onPick: onFolder },
      ]}
    />
  );
}

/** Code's start screen: what to do, and in which project. Nothing is made until a message is sent. */
export function CodeHome({ composer, projects, current, chatCount, onProject, onFolder, footer }: { composer: ReactNode; /** Most recently used first. */ projects: Project[]; current: Project | null; chatCount: (id: string) => number; onProject: (id: string) => void; onFolder: () => void; footer?: ReactNode }) {
  return (
    <div className="home">
      <div className="home-inner">
        <h1>What are we building?</h1>
        {current ? (
          composer
        ) : (
          <div className="code-start">
            <p className="muted">Open your project's folder to start. Its chats stay together here.</p>
            <button className="btn primary" onClick={onFolder}>
              <FolderOpen size={16} /> Open a folder
            </button>
          </div>
        )}
        {current && (
          <section aria-label="Your projects">
            <div className="code-projects-head">
              <h2>Your projects</h2>
              <button className="text-btn" onClick={onFolder}>
                <FolderOpen size={15} /> Open a folder
              </button>
            </div>
            <div className="code-projects">
              {projects.slice(0, 6).map((p) => {
                const n = chatCount(p.id);
                return (
                  <button key={p.id} className="code-project" aria-pressed={p.id === current.id} title={p.path} onClick={() => onProject(p.id)}>
                    <span className="code-project-name">
                      <Folder size={15} /> <span>{p.name}</span>
                    </span>
                    <span className="code-project-sub">{p.path}</span>
                    <span className="code-project-sub">{n === 0 ? "No chats yet" : `${n} chat${n === 1 ? "" : "s"}`}</span>
                  </button>
                );
              })}
            </div>
          </section>
        )}
        {footer}
      </div>
    </div>
  );
}
