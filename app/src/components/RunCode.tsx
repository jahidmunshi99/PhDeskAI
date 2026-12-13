import { createContext, useContext, useEffect, useRef } from "react";
import { Modal } from "./Dialogs";

/** What a code block's "Run" button can do here. No provider = no Run button. */
export interface RunCode {
  /** Opens the Terminal panel and types the command there (the user already clicked, and confirmed if asked). */
  run: (command: string) => void;
  /** Set when running is not possible right now: the button is disabled and this is its tooltip. */
  disabled?: string | null;
  /** Where the command runs, for the button's tooltip ("the project folder"). */
  where?: string;
}

export const RunCodeContext = createContext<RunCode | null>(null);

export const useRunCode = () => useContext(RunCodeContext);

const SHELL_LANGS = new Set(["bash", "sh", "zsh", "shell", "console", "shell-session", "shellsession"]);

/** The command a shell code block runs, or null when the block is not a shell block. */
export function shellCommand(lang: string, text: string): string | null {
  const l = lang.toLowerCase();
  if (!SHELL_LANGS.has(l)) return null;
  let lines = text.replace(/\r\n?/g, "\n").split("\n");
  // A console transcript: keep the "$ " lines (the commands), drop the printed output.
  if (l === "console" || l === "shell-session" || l === "shellsession") {
    const cmds = lines.filter((x) => /^\s*\$\s/.test(x));
    // No prompt line at all = only printed output: nothing to run.
    if (!cmds.length) return null;
    lines = cmds.map((x) => x.replace(/^\s*\$\s/, ""));
  }
  // Blank lines at the ends only.
  while (lines.length && !lines[0]!.trim()) lines.shift();
  while (lines.length && !lines[lines.length - 1]!.trim()) lines.pop();
  const cmd = lines.join("\n");
  return cmd.trim() ? cmd : null;
}

/** "Run this in the terminal?" with the whole command. Cancel has the focus; nothing runs without a click on Run. */
export function RunConfirm({ command, risky, onRun, onClose }: { command: string; /** null = the check itself failed */ risky: boolean | null; onRun: () => void; onClose: () => void }) {
  const cancel = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    cancel.current?.focus();
  }, []);
  return (
    <Modal title="Run this in the terminal?" onClose={onClose}>
      {risky && <p className="small warn">This command may change or delete things, reach another computer, or run code it fetches. Read it before running.</p>}
      {risky === null && <p className="small warn">PhDeskAI could not check this command. Read it before running.</p>}
      <pre className="cmd run-cmd">{command}</pre>
      <div className="modal-actions">
        <button ref={cancel} className="btn" onClick={onClose}>
          Cancel
        </button>
        <button
          className="btn"
          onClick={() => {
            onClose();
            onRun();
          }}
        >
          Run
        </button>
      </div>
    </Modal>
  );
}
