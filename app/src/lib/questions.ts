/** Multiple-choice questions at the end of an answer ("1. …? a) … (recommended) b) …"), turned into a card. */

export interface QuestionOption {
  key: string;
  label: string;
  recommended: boolean;
}

export interface Question {
  n: number;
  text: string;
  options: QuestionOption[];
}

export interface ParsedQuestions {
  questions: Question[];
}

// "1. text", "1) text", "**1.** text", "### 1. text", "- 1. text"
const QUESTION = /^\s*(?:#{1,6}\s+)?(?:[-*•]\s+)?(?:\*\*|__)?(\d{1,2})[.)](?:\*\*|__)?\s+(.+)$/;
// "a) text", "(a) text", "a. text", "- a) text", "**a)** text"
const OPTION = /^\s*(?:[-*•]\s+)?(?:\*\*|__)?\(?([a-hA-H])[).](?:\*\*|__)?\s+(.+)$/;
// A recommended marker inside an option: "(recommended)", "[Recommended]", "(recommended: fastest)", "— recommended".
const RECOMMENDED = /\s*(?:[(\[]\s*(?:\*\*|__|\*|_)?\s*recommended\b[^)\]]*[)\]]|[—–-]\s*(?:\*\*|__|\*|_)?recommended(?:\*\*|__|\*|_)?\s*$)/i;

/** Drops bold/italic markers so the chip shows plain words. */
function plain(s: string): string {
  return s
    .replace(/\*\*|__/g, "")
    .replace(/^[*_]+|[*_]+$/g, "")
    .replace(/\s+/g, " ")
    .trim();
}

function option(key: string, raw: string): QuestionOption {
  const recommended = RECOMMENDED.test(raw);
  const label = plain(raw.replace(RECOMMENDED, ""));
  return { key: key.toLowerCase(), label, recommended };
}

/**
 * Options written on the question's own line: "Which one? a) X (recommended) b) Y".
 * Returns the question text and the options, or no options when the line has fewer than two in a-b-c order.
 */
function splitSameLine(line: string): { text: string; options: QuestionOption[] } {
  const marks: { key: string; at: number; end: number }[] = [];
  const re = /(^|\s)\(?([a-h])\)\s+/g;
  let m: RegExpExecArray | null;
  while ((m = re.exec(line))) {
    const want = String.fromCharCode(97 + marks.length);
    if (m[2] === want) marks.push({ key: m[2], at: m.index + m[1]!.length, end: m.index + m[0].length });
  }
  if (marks.length < 2) return { text: line, options: [] };
  const options = marks.map((k, i) => option(k.key, line.slice(k.end, i + 1 < marks.length ? marks[i + 1]!.at : undefined)));
  return { text: line.slice(0, marks[0]!.at), options };
}

/**
 * The questions the answer ENDS with, or null. Rules:
 * - a question is a numbered line ("1." or "1)"); its options are the lettered lines after it ("a)", "(a)", "a."),
 *   or lettered parts of its own line; letters run a, b, c… in order;
 * - every question needs at least two options; numbers go up;
 * - any other non-blank line ends the block, so only a block at the very end of the text counts
 *   (a numbered list in the middle of an answer never becomes a card);
 * - a numbered line with no options just before the questions (a plain list item) is dropped from the block.
 */
export function parseQuestions(text: string): ParsedQuestions | null {
  let block: Question[] = [];
  for (const raw of text.replace(/\r\n?/g, "\n").split("\n")) {
    const line = raw.trimEnd();
    if (!line.trim()) continue;
    const cur = block[block.length - 1];
    const o = OPTION.exec(line);
    if (o && cur) {
      const key = o[1]!.toLowerCase();
      if (key === String.fromCharCode(97 + cur.options.length)) {
        cur.options.push(option(key, o[2]!));
        continue;
      }
    }
    const q = QUESTION.exec(line);
    // An indented line that is neither a question nor an option continues the last option's words.
    const last = cur?.options[cur.options.length - 1];
    if (!q && !o && last && /^\s{2,}\S/.test(line)) {
      const more = option(last.key, line);
      last.label = `${last.label} ${more.label}`.trim();
      last.recommended ||= more.recommended;
      continue;
    }
    if (q && !(o && cur)) {
      const n = Number(q[1]);
      // A question with too few options before this one: the block so far was an ordinary list.
      if (cur && cur.options.length < 2) block = [];
      const prev = block[block.length - 1];
      if (prev && n <= prev.n) block = [];
      const same = splitSameLine(q[2]!);
      block.push({ n, text: plain(same.text), options: same.options });
      continue;
    }
    block = [];
  }
  if (!block.length || block.some((q) => q.options.length < 2 || !q.text)) return null;
  return { questions: block };
}

/** The reply that answers the card: "1/a, 2/b". */
export function replyFor(questions: Question[], picks: Record<number, string>): string {
  return questions.map((q) => `${q.n}/${picks[q.n] ?? defaultPick(q)}`).join(", ");
}

/** The recommended option, else the first. */
export function defaultPick(q: Question): string {
  return (q.options.find((o) => o.recommended) ?? q.options[0]!).key;
}

/** The tail of a chat, as far as the question card needs it (a Message has these fields). */
interface TailMessage {
  role: string;
  tool?: { name: string; status: string; meta?: Record<string, unknown> } | null;
}

/**
 * The card of an `ask_user` step: its meta is `{questions:[{n, text, options:[{key, label, recommended}]}]}`
 * (checked in Rust; checked again here so a damaged chat file can't break the view). Null when not that shape.
 */
export function fromAskUser(meta: unknown): ParsedQuestions | null {
  const qs = (meta as { questions?: unknown } | null | undefined)?.questions;
  if (!Array.isArray(qs) || !qs.length || qs.length > 4) return null;
  const out: Question[] = [];
  for (const [i, q] of qs.entries()) {
    const text = (q as { text?: unknown })?.text;
    const opts = (q as { options?: unknown })?.options;
    if (typeof text !== "string" || !text.trim() || !Array.isArray(opts) || opts.length < 2 || opts.length > 4) return null;
    const options: QuestionOption[] = [];
    for (const [j, o] of opts.entries()) {
      const label = (o as { label?: unknown })?.label;
      if (typeof label !== "string" || !label.trim()) return null;
      options.push({ key: String.fromCharCode(97 + j), label, recommended: (o as { recommended?: unknown }).recommended === true });
    }
    out.push({ n: i + 1, text, options });
  }
  return { questions: out };
}

/**
 * Questions the chat ENDS with from an `ask_user` step: the last messages are that answer's tool steps
 * (ask_user ends the answer), and one of them asked. Null otherwise.
 */
export function askUserAtEnd(messages: TailMessage[]): ParsedQuestions | null {
  for (let i = messages.length - 1; i >= 0; i--) {
    const m = messages[i]!;
    if (m.role !== "tool") return null;
    if (m.tool?.name === "ask_user" && m.tool.status === "ok") return fromAskUser(m.tool.meta);
  }
  return null;
}
