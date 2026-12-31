import { useCallback, useEffect, useId, useRef, useState, type FormEvent, type KeyboardEvent, type RefObject } from "react";
import type { ApprovalBody, ApprovalCard, ApprovalChoice, ApprovalQuestion, ApprovalReply, ApprovalSecretMetadata } from "../../generated/v1-approvals";
import {
  CHOICE_LABELS, EMPTY_ANSWER, MAX_ANSWER_CHARS, buildAnswers, isBusy, noticeFor, t3Interaction, toggleOption,
  type AnswerDraft, type Interaction, type InteractionState, type QuestionDraft,
} from "./approvalInteractionModel";
import { interactionStore, useInteractions, type InteractionStore } from "./useInteractions";
import "./approvalInbox.css";

type BodyOf<K extends ApprovalBody["kind"]> = Extract<ApprovalBody, { kind: K }>;
type Send = (reply: ApprovalReply) => void;

function Notice({ code }: { code: string }) {
  return <p className="ai-notice ai-notice-stale" role="alert" data-code={code}>{noticeFor(code)}</p>;
}

function Facts({ rows }: { rows: [string, string][] }) {
  return (
    <dl className="ai-facts">
      {rows.filter(([, value]) => value !== "").map(([label, value]) => (
        <div key={label}><dt>{label}</dt><dd>{value}</dd></div>
      ))}
    </dl>
  );
}

function ApprovalForm({ body, disabled, send }: { body: BodyOf<"approval">; disabled: boolean; send: Send }) {
  const [choice, setChoice] = useState<ApprovalChoice | null>(null);
  return (
    <>
      <Facts rows={[["Action", body.action], ["Target", body.target], ["Scope", body.scope], ["Effect", body.effect]]} />
      {choice === null ? (
        <div className="ai-actions">
          {body.allowed.map(option => (
            <button key={option} type="button" className="ai-action" data-choice={option} disabled={disabled}
              onClick={() => setChoice(option)}>{CHOICE_LABELS[option]}</button>
          ))}
        </div>
      ) : (
        <div className="ai-actions" role="group" aria-label={`Confirm: ${CHOICE_LABELS[choice]}`}>
          <button type="button" className="ai-action" data-choice={choice} disabled={disabled}
            onClick={() => { setChoice(null); send({ kind: "approval", decision: choice }); }}>
            Confirm: {CHOICE_LABELS[choice]}
          </button>
          <button type="button" className="ai-action" disabled={disabled} onClick={() => setChoice(null)}>Back</button>
        </div>
      )}
    </>
  );
}

function QuestionField({ question, answer, disabled, onChange }: {
  question: ApprovalQuestion; answer: AnswerDraft; disabled: boolean; onChange: (answer: AnswerDraft) => void;
}) {
  // The inbox and a thread can show the same question, and radio groups are page-wide.
  const group = useId();
  const multiple = question.mode === "multiple";
  return (
    <fieldset className="ai-question" disabled={disabled}>
      <legend>{question.text}{question.required ? "" : " (optional)"}</legend>
      {question.mode !== "text" && question.options.map(option => (
        <label key={option.id} className="ai-option">
          <input type={multiple ? "checkbox" : "radio"} name={group} checked={answer.options.includes(option.id)}
            onChange={() => onChange(toggleOption(question, answer, option.id))} />
          <span>{option.label}{option.description && <small>{option.description}</small>}</span>
        </label>
      ))}
      {(question.allow_text || question.mode === "text") && (
        <textarea className="ai-input" rows={2} value={answer.text} maxLength={MAX_ANSWER_CHARS * 2}
          aria-label={question.mode === "text" ? question.text : `Other answer: ${question.text}`}
          placeholder={question.mode === "text" ? undefined : "Other answer"}
          onChange={event => onChange({ options: [], text: event.currentTarget.value })} />
      )}
      {!question.required && !multiple && answer.options.length > 0 && (
        <button type="button" className="ai-action" onClick={() => onChange(EMPTY_ANSWER)}>Clear answer</button>
      )}
    </fieldset>
  );
}

function QuestionForm({ body, disabled, send }: { body: BodyOf<"question">; disabled: boolean; send: Send }) {
  const [draft, setDraft] = useState<QuestionDraft>({});
  const [problem, setProblem] = useState<string | null>(null);
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (disabled) return;
    const result = buildAnswers(body.questions, draft);
    setProblem(result.ok ? null : result.problem);
    if (result.ok) send({ kind: "question", answers: result.answers });
  };
  return (
    <form className="ai-form" onSubmit={submit}>
      {body.questions.map(question => (
        <QuestionField key={question.id} question={question} answer={draft[question.id] ?? EMPTY_ANSWER} disabled={disabled}
          onChange={answer => setDraft(current => ({ ...current, [question.id]: answer }))} />
      ))}
      {problem && <p className="ai-notice ai-notice-error" role="alert">{problem}</p>}
      <div className="ai-actions"><button type="submit" className="ai-action" disabled={disabled}>Send answers</button></div>
    </form>
  );
}

/** Empties the field when it leaves the page or the window is hidden, so the value does not outlive the form. */
function useClearedInput(): [RefObject<HTMLInputElement | null>, (node: HTMLInputElement | null) => void] {
  const input = useRef<HTMLInputElement | null>(null);
  const attach = useCallback((node: HTMLInputElement | null) => {
    if (input.current && input.current !== node) input.current.value = "";
    input.current = node;
  }, []);
  // eslint-disable-next-line no-restricted-syntax -- hiding the window is a document event that React does not deliver
  useEffect(() => {
    const onHide = () => { if (document.hidden && input.current) input.current.value = ""; };
    document.addEventListener("visibilitychange", onHide);
    return () => document.removeEventListener("visibilitychange", onHide);
  }, []);
  return [input, attach];
}

/** Reads the value once and empties the field before anything is sent. */
function takeValue(input: RefObject<HTMLInputElement | null>): string {
  const value = input.current?.value ?? "";
  if (input.current) input.current.value = "";
  return value;
}

function SecretDialog({ label, hint, onSubmit, onClose }: {
  label: string; hint: string; onSubmit: (value: string) => void; onClose: () => void;
}) {
  const [input, attach] = useClearedInput();
  const [empty, setEmpty] = useState(false);
  const title = useId();
  const attachAndFocus = useCallback((node: HTMLInputElement | null) => { attach(node); node?.focus(); }, [attach]);
  const submit = (event: FormEvent) => {
    event.preventDefault();
    const value = takeValue(input);
    if (value === "") setEmpty(true);
    else onSubmit(value);
  };
  const onKeyDown = (event: KeyboardEvent<HTMLFormElement>) => {
    if (event.key === "Escape") {
      event.stopPropagation();
      onClose();
      return;
    }
    if (event.key !== "Tab") return;
    const stops = [...event.currentTarget.querySelectorAll<HTMLElement>("input, button")];
    const edge = event.shiftKey ? stops[0] : stops[stops.length - 1];
    if (document.activeElement !== edge) return;
    event.preventDefault();
    (event.shiftKey ? stops[stops.length - 1] : stops[0]).focus();
  };
  return (
    <div className="ai-backdrop">
      <form className="ai-dialog" role="dialog" aria-modal="true" aria-labelledby={title} autoComplete="off"
        onSubmit={submit} onKeyDown={onKeyDown}>
        <h3 id={title} className="ai-title">{label}</h3>
        {hint && <p className="ai-sub">{hint}</p>}
        <input ref={attachAndFocus} className="ai-input" type="password" aria-label="Secret value" autoComplete="off"
          autoCapitalize="off" autoCorrect="off" spellCheck={false} data-1p-ignore data-lpignore="true" />
        {empty && <Notice code="empty_secret" />}
        <div className="ai-actions">
          <button type="submit" className="ai-action">Submit secret</button>
          <button type="button" className="ai-action" onClick={onClose}>Close</button>
        </div>
      </form>
    </div>
  );
}

function SecretForm({ secret, state, stopped, store }: {
  secret: ApprovalSecretMetadata; state: InteractionState; stopped: boolean; store: InteractionStore;
}) {
  const [open, setOpen] = useState(false);
  const opener = useRef<HTMLButtonElement>(null);
  const ready = state.phase === "ready";
  // Emergency Stop still allows a cancel. A failed list does not, because the prompt may be gone.
  const listFailed = store.getSnapshot().secretsProblem !== null;
  const close = () => { setOpen(false); opener.current?.focus(); };
  return (
    <>
      {secret.hint && <p className="ai-preview">{secret.hint}</p>}
      <div className="ai-actions">
        <button ref={opener} type="button" className="ai-action" disabled={!ready || stopped}
          aria-label={`Enter secret: ${secret.label}`} onClick={() => setOpen(true)}>Enter secret</button>
        <button type="button" className="ai-action" data-choice="cancel" disabled={!ready || listFailed}
          aria-label={`Cancel request: ${secret.label}`} onClick={() => void store.cancelSecret(secret.request_id)}>
          Cancel request
        </button>
      </div>
      {open && ready && !stopped && (
        <SecretDialog label={secret.label} hint={secret.hint} onClose={close}
          onSubmit={value => { close(); void store.submitSecret(secret.request_id, value); }} />
      )}
    </>
  );
}

const CARD_STATE_TEXT: Record<Exclude<ApprovalCard["state"], "pending">, string> = {
  sending: "Reply in progress.",
  recorded: "Reply recorded.",
  unconfirmed: "An earlier reply is not confirmed. Review the request in T3.",
  unavailable: "Complete in T3",
};
const PHASE_TEXT: Partial<Record<InteractionState["phase"], string>> = {
  sending: "Sending…",
  checking: "Checking…",
  recorded: "Recorded.",
};

function titleOf(body: ApprovalBody): string {
  if (body.kind === "approval") return body.title;
  return body.kind === "question" ? "Question" : body.label;
}

function T3Body({ card, disabled, send }: { card: ApprovalCard; disabled: boolean; send: Send }) {
  const { body } = card;
  if (body.kind === "approval") return <ApprovalForm body={body} disabled={disabled} send={send} />;
  if (body.kind === "question") return <QuestionForm body={body} disabled={disabled} send={send} />;
  return (
    <>
      {body.hint && <p className="ai-preview">{body.hint}</p>}
      <p className="ai-notice">Complete in T3</p>
    </>
  );
}

export interface InteractionCardProps {
  item: Interaction;
  /** The last read failed or replies are paused, so nothing may be sent. */
  readOnly: boolean;
  store?: InteractionStore;
}

export function InteractionCard({ item, readOnly, store = interactionStore }: InteractionCardProps) {
  const state = store.stateOf(item.id);
  const { phase, attempt, notice } = state;
  const t3 = item.source === "t3" ? item.card : null;
  const secretInT3 = t3?.body.kind === "secret";
  const elsewhere = t3 && !attempt && t3.state !== "pending" ? CARD_STATE_TEXT[t3.state] : null;
  const status = PHASE_TEXT[phase] ?? elsewhere;
  const by = t3 ? `requested by ${t3.requested_by} · ${t3.requested_at}` : "requested through Orbis";
  const expires = item.source === "t3" ? item.card.expires_at : item.secret.expires_at;
  return (
    <li className="ai-item" data-source={item.source} data-phase={phase} data-request={item.id}>
      <div className="ai-item-head">
        <span className="ai-item-title">{item.source === "t3" ? titleOf(item.card.body) : item.secret.label}</span>
        <span className="ai-badge">{secretInT3 ? "Waiting in T3" : item.source === "t3" ? "T3" : "Secret"}</span>
      </div>
      <div className="ai-meta">{by}{expires ? ` · expires ${expires}` : ""}</div>
      {t3 ? (
        // A new revision is a new request, so nothing typed for the old one is kept.
        <T3Body key={`${t3.revision}:${t3.action_sha256}`} card={t3}
          disabled={readOnly || phase !== "ready" || elsewhere !== null}
          send={reply => void store.respond(t3, reply)} />
      ) : item.source === "orbis" && (
        <SecretForm secret={item.secret} state={state} stopped={readOnly} store={store} />
      )}
      {status && <p className="ai-decided" role="status">{status}</p>}
      {notice && !isBusy(state) && <Notice code={notice} />}
      {phase === "unconfirmed" && attempt && (
        <div className="ai-actions">
          <button type="button" className="ai-action" data-action="reconcile" onClick={() => void store.check(item.id)}>
            Check status
          </button>
        </div>
      )}
    </li>
  );
}

export function SignInForm({ store = interactionStore }: { store?: InteractionStore }) {
  const [username, setUsername] = useState("");
  const [password, attach] = useClearedInput();
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (busy) return;
    setBusy(true);
    setProblem(await store.signIn(username, takeValue(password)));
    setBusy(false);
  };
  return (
    <form className="ai-form" aria-label="Owner sign-in" onSubmit={event => void submit(event)}>
      <input className="ai-input" aria-label="Username" autoComplete="username" required value={username}
        onChange={event => setUsername(event.currentTarget.value)} />
      <input className="ai-input" ref={attach} type="password" aria-label="Password" autoComplete="current-password" required />
      {problem && <Notice code={problem} />}
      <div className="ai-actions"><button type="submit" className="ai-action" disabled={busy}>Sign in</button></div>
    </form>
  );
}

/** Open requests of one T3 thread. Shows nothing when there are none. */
export function ThreadInteractions({ threadId, store = interactionStore }: { threadId: string; store?: InteractionStore }) {
  const view = useInteractions(store);
  const cards = view.cards?.filter(card => card.thread_id === threadId) ?? [];
  if (cards.length === 0) return null;
  const problem = view.stopped ? "replies_stopped" : view.t3Problem;
  return (
    <section className="ai-thread" aria-label="Requests in this thread">
      {problem && <Notice code={problem} />}
      <ul className="ai-list">
        {cards.map(card => <InteractionCard key={card.id} item={t3Interaction(card)} readOnly={problem !== null} store={store} />)}
      </ul>
    </section>
  );
}
