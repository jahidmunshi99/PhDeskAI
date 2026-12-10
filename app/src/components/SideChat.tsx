import { useEffect, useRef, useState } from "react";
import { Maximize2, MessagesSquare, Plus } from "lucide-react";
import type { Chat, LiveRun, Message } from "../lib/types";
import { ApprovalCard, AssistantMessage, ToolCard, UserMessage } from "./Messages";
import { Composer, type Outgoing } from "./Composer";
import { MessageActions, MessageEditor } from "./MessageActions";

interface Props {
  head: React.ReactNode;
  chat: Chat | null;
  run: LiveRun | undefined;
  canCapture: boolean;
  visionOff: boolean;
  onSend: (o: Outgoing) => Promise<boolean>;
  /** Edit (text given) or Retry (null) one of the user's messages; later messages go. */
  onRewind: (messageId: string, text: string | null) => void;
  onFork: (messageId: string) => void;
  onStop: () => void;
  onAnswer: (approvalId: string, decision: string, reason?: string) => void;
  onNew: () => void;
  onOpenMain: () => void;
  onError: (m: string) => void;
  onImage: (url: string) => void;
}

/** A second chat beside the current one: quick questions without interrupting the main chat. */
export function SideChat({ head, chat, run, canCapture, visionOff, onSend, onRewind, onFork, onStop, onAnswer, onNew, onOpenMain, onError, onImage }: Props) {
  const scroller = useRef<HTMLDivElement>(null);
  const [editing, setEditing] = useState<string | null>(null);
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
        {chat?.messages.map((m, i) => {
          const last = i === chat.messages.length - 1;
          const isEditing = m.role === "user" && editing === m.id && !running;
          // The same icon row as the main chat: under the user's messages and under final answers.
          const hasRow = !isEditing && (m.role === "user" || (m.role === "assistant" && (!!m.content.trim() || !!m.images?.length) && !m.tool_calls?.length && !(running && last)));
          return (
            <div key={m.id} className={hasRow ? "msg-item has-actions" : "msg-item"}>
              {m.role === "user" ? (
                <UserMessage
                  m={m}
                  onImage={onImage}
                  editor={
                    isEditing ? (
                      <MessageEditor
                        initial={m.content}
                        onCancel={() => setEditing(null)}
                        onSave={(text) => {
                          setEditing(null);
                          onRewind(m.id, text.trim() === m.content.trim() ? null : text);
                        }}
                      />
                    ) : undefined
                  }
                />
              ) : m.role === "assistant" ? (
                <AssistantMessage m={m} live={false} answeredCalls={answered} showPending={false} onImage={onImage} />
              ) : (
                <ToolCard m={m} />
              )}
              {hasRow && (
                <MessageActions
                  m={m}
                  always={last}
                  onEdit={!running && m.role === "user" ? () => setEditing(m.id) : undefined}
                  onRetry={!running && m.role === "user" ? () => onRewind(m.id, null) : undefined}
                  onFork={!running ? () => onFork(m.id) : undefined}
                  onError={(e) => onError(e instanceof Error ? e.message : String(e))}
                />
              )}
            </div>
          );
        })}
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
