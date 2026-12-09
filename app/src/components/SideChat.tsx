import { useEffect, useRef } from "react";
import { Maximize2, MessagesSquare, Plus } from "lucide-react";
import type { Chat, LiveRun, Message } from "../lib/types";
import { ApprovalCard, AssistantMessage, ToolCard, UserMessage } from "./Messages";
import { Composer, type Outgoing } from "./Composer";

interface Props {
  head: React.ReactNode;
  chat: Chat | null;
  run: LiveRun | undefined;
  canCapture: boolean;
  visionOff: boolean;
  onSend: (o: Outgoing) => Promise<boolean>;
  onStop: () => void;
  onAnswer: (approvalId: string, decision: string, reason?: string) => void;
  onNew: () => void;
  onOpenMain: () => void;
  onError: (m: string) => void;
  onImage: (url: string) => void;
}

/** A second chat beside the current one: quick questions without interrupting the main chat. */
export function SideChat({ head, chat, run, canCapture, visionOff, onSend, onStop, onAnswer, onNew, onOpenMain, onError, onImage }: Props) {
  const scroller = useRef<HTMLDivElement>(null);
  const running = !!run?.running;
  const answered = new Set(chat?.messages.filter((m) => m.role === "tool").map((m) => m.tool_call_id ?? "") ?? []);
  useEffect(() => {
    const el = scroller.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [chat?.messages.length, run?.streaming?.content, run?.approvals.length]);
  return (
    <aside className="browser-pane side-panel" aria-label="Side chat">
      {head}
      <div className="panel-sub">
        <span className="grow file-path">{chat ? (chat.messages.length ? chat.title : "Side chat") : ""}</span>
        <button className="icon-btn sm" aria-label="New side chat" title="New side chat" disabled={running} onClick={onNew}>
          <Plus size={15} />
        </button>
        <button className="icon-btn sm" aria-label="Open in the main view" title="Open in the main view" disabled={!chat?.messages.length} onClick={onOpenMain}>
          <Maximize2 size={14} />
        </button>
      </div>
      <div className="panel-body side-thread" ref={scroller}>
        {chat && chat.messages.length === 0 && !running && (
          <div className="panel-empty">
            <MessagesSquare size={26} />
            <p>Side chat</p>
            <p className="small muted">Ask something on the side without interrupting the main chat. It can read the same project but changes nothing.</p>
          </div>
        )}
        {chat?.messages.map((m) =>
          m.role === "user" ? (
            <UserMessage key={m.id} m={m} onImage={onImage} />
          ) : m.role === "assistant" ? (
            <AssistantMessage key={m.id} m={m} live={false} answeredCalls={answered} showPending={false} onImage={onImage} />
          ) : (
            <ToolCard key={m.id} m={m} />
          ),
        )}
        {run?.streaming && <AssistantMessage m={run.streaming as Message} live answeredCalls={answered} showPending={false} />}
        {run?.approvals.map((a) => (
          <ApprovalCard key={a.approval_id} a={a} onAnswer={(d, reason) => onAnswer(a.approval_id, d, reason)} />
        ))}
        {run?.error && <div className="error-card">{run.error}</div>}
        {running && !run?.streaming && (
          <div className="typing pad-l">
            <span />
            <span />
            <span />
          </div>
        )}
      </div>
      {chat && (
        <div className="composer-wrap side-composer">
          <Composer
            projectId={chat.project_id}
            running={running}
            canCapture={canCapture}
            visionOff={visionOff}
            onSend={onSend}
            onQueue={() => onError("Wait for the answer to finish.")}
            queued={[]}
            onUnqueue={() => {}}
            onStop={onStop}
            onError={onError}
            onAddFolder={() => {}}
            focusKey={chat.id}
          />
        </div>
      )}
    </aside>
  );
}
