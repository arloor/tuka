import { useRef, useState } from "react";
import { DocumentTextIcon } from "@heroicons/react/24/outline";
import {
  asRecord, copyTextToClipboard, eventText, isUserEvent, MarkdownBlock, toolPartLocationKey,
  type AgentEvent, type ToolExecutionIndex,
} from "./agent-view";

const ticketPattern = /^([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})(?:\s+([\s\S]+))?$/i;

export function parseWorkCommand(text: string) {
  const match = /^(\/plan|\/approve|\/keep)(?:\s+([\s\S]+))?$/.exec(text.trim());
  if (!match) return null;
  const [, command, rest = ""] = match;
  if (command === "/plan") return { kind: "plan", label: "Plan", body: rest || "进入 Plan 模式", ticket: "" } as const;
  const ticket = ticketPattern.exec(rest);
  if (command === "/approve" && ticket) {
    return { kind: "approve", label: "✓ 已批准实施方案，开始执行", body: ticket[2] ?? "", ticket: ticket[1] } as const;
  }
  if (command === "/keep" && (!rest || (ticket && !ticket[2]))) {
    return { kind: "keep", label: "已仅保留实施方案，退出计划模式", body: "", ticket: ticket?.[1] ?? "" } as const;
  }
  return null;
}

export function approvalCommand(ticket: string, draft: string) {
  const note = draft.trim();
  return `/approve ${ticket}${note ? ` ${note}` : ""}`;
}

const marks: Record<string, string> = {
  pending: "○", in_progress: "◉", completed: "✓", blocked: "阻塞", cancelled: "取消",
};

export function workCards(index: ToolExecutionIndex, events: AgentEvent[]) {
  const planTickets = new Map<number, string>();
  for (const { call, result, resultLocation } of index.byCallLocation.values()) {
    if (call?.name !== "write_artifact" || asRecord(call.args)?.type !== "implementation_plan" || !resultLocation) continue;
    const saved = asRecord(result?.result);
    if (typeof saved?.work_id !== "string" || typeof saved.revision !== "number" ||
        typeof saved.approval !== "string") continue;
    const approval = parseWorkCommand(saved.approval);
    if (approval?.kind === "approve" && !approval.body) {
      planTickets.set(resultLocation.eventIndex, approval.ticket);
    }
  }
  let reviewing = false;
  let pendingTicket = "";
  let lastKeep = -1;
  const commands = events.flatMap((event, eventIndex) => {
    const planTicket = planTickets.get(eventIndex);
    if (planTicket) {
      reviewing = true;
      pendingTicket = planTicket;
    }
    const command = isUserEvent(event) ? parseWorkCommand(eventText(event)) : null;
    if (!command) return [];
    switch (command.kind) {
      case "plan":
        reviewing = true;
        break;
      case "approve":
        if (command.ticket !== pendingTicket) return [];
        reviewing = false;
        break;
      case "keep":
        if (!reviewing || (command.ticket && command.ticket !== pendingTicket)) return [];
        reviewing = false;
        lastKeep = eventIndex;
        break;
    }
    pendingTicket = "";
    return [{ ...command, eventIndex }];
  });
  const seen = new Set<string>();
  return Array.from(index.byCallLocation.values()).reverse().flatMap(({ call, result, callLocation, resultLocation }) => {
    const data = asRecord(call?.args);
    const saved = asRecord(result?.result);
    if (!callLocation || !data || !saved || typeof saved.work_id !== "string" ||
        typeof saved.revision !== "number") return [];
    const kind = call?.name === "update_todos" ? "todos" : data.type;
    if (call?.name !== "update_todos" && (call?.name !== "write_artifact" ||
        (kind !== "implementation_plan" && kind !== "walkthrough"))) return [];
    if (kind !== "todos" && (typeof data.title !== "string" || typeof data.content !== "string")) return [];
    if (kind === "todos" && (resultLocation ?? callLocation).eventIndex < lastKeep) return [];
    const group = `${saved.work_id}:${kind}`;
    const artifactId = typeof saved.artifact_id === "string" ? saved.artifact_id : "";
    const latestKey = artifactId || (kind === "todos" ? group : String(kind));
    const latest = !seen.has(latestKey);
    if (kind === "todos" && !latest) return [];
    seen.add(latestKey);
    const todos = kind === "todos" && Array.isArray(data.todos)
      ? data.todos.map(asRecord).filter((todo) => todo !== null) : [];
    const progress = `${todos.filter((todo) => todo.status === "completed").length}/${todos.length}`;
    const title = String(data.title ?? "");
    const revision = saved.revision;
    const receipt = typeof saved.approval === "string" ? parseWorkCommand(saved.approval) : null;
    const ticket = kind === "implementation_plan" && receipt?.kind === "approve" && !receipt.body
      ? receipt.ticket : "";
    let status: "history" | "current" | "pending" | "approved" | "kept" =
      latest ? "current" : "history";
    if (latest && ticket) {
      const approved = artifactId && events.some((event, i) => i > (resultLocation ?? callLocation).eventIndex && isUserEvent(event) && parseWorkCommand(eventText(event))?.kind === "approve" && parseWorkCommand(eventText(event))?.ticket === ticket);
      const close = commands.find((command) =>
        command.eventIndex > (resultLocation ?? callLocation).eventIndex &&
        (command.kind === "plan" || command.ticket === ticket ||
          (command.kind === "keep" && !command.ticket)),
      );
      status = approved || close?.kind === "approve" ? "approved" : close?.kind === "keep" ? "kept" :
        !artifactId && close?.kind === "plan" ? "history" : "pending";
    }
    return [{
      key: `${group}:${revision}`, location: toolPartLocationKey(callLocation),
      group, kind, latest, title, revision, status, todos, artifactId,
      path: typeof saved.file_path === "string" ? saved.file_path : "",
      unavailable: saved.file_unavailable === true,
      source: typeof saved.source === "string" ? saved.source : "",
      heading: kind === "todos" ? `任务清单 ${progress}` :
        `${kind === "walkthrough" ? "完工说明" : "实施方案"} · ${title}`,
      content: String(data.content ?? ""),
      approval: status === "pending" ? approvalCommand(ticket, "") : "",
      ticket,
    }];
  });
}

export type WorkCard = ReturnType<typeof workCards>[number];
export type ReviewActions = {
  disabled: boolean;
  hasDraft: boolean;
  approve: (card: WorkCard) => void;
  comment: (card: WorkCard, quote?: string) => void;
};

function ReviewButtons({ card, review, onComment }: { card: WorkCard; review: ReviewActions; onComment: () => void }) {
  return <div className="agent-work-actions">
    <button type="button" className="agent-work-primary" disabled={review.disabled} onClick={() => review.approve(card)}>
      {review.hasDraft ? "附注并批准" : "批准并执行"}
    </button>
    <button type="button" onMouseDown={(event) => event.preventDefault()} onClick={onComment}>提出修改</button>

  </div>;
}

const statusLabels = { pending: "待审阅", approved: "已批准", kept: "已保留", history: "历史版本", current: "当前版本" };

export function WorkDocument({ card, previous, review, compact = false }: {
  card: WorkCard;
  previous?: WorkCard;
  review?: ReviewActions;
  compact?: boolean;
}) {
  const cardRef = useRef<HTMLElement>(null);
  const [expanded, setExpanded] = useState<boolean>();
  const [pathCopied, setPathCopied] = useState(false);
  const [copied, setCopied] = useState(false);
  const open = expanded ?? (!compact && (card.status === "pending" ||
    (card.kind === "walkthrough" && card.latest)));
  return <section ref={cardRef} className="agent-work-document" data-status={card.status}>
    <header>
      <DocumentTextIcon aria-hidden="true" />
      <strong>{card.heading}</strong>
      <span className="agent-work-badge">v{card.revision}</span>
      <span className="agent-work-badge" data-status={card.status}>{statusLabels[card.status]}</span>
    </header>
    <div className="agent-work-actions">
      <button type="button" aria-expanded={open} onClick={() => setExpanded(!open)}>{open ? "折叠" : "展开"}</button>
      <button type="button" onClick={async () => setCopied(await copyTextToClipboard(card.content))}>
        {copied ? "已复制" : "复制 Markdown"}
      </button>
      {card.path && review && <button type="button" title={card.path} onClick={async () => setPathCopied(await copyTextToClipboard(card.path))}>{pathCopied ? "已复制服务端路径" : "复制服务端路径"}</button>}
      {card.source && <span title={card.source}>已导入</span>}
      {card.unavailable && <span>文件不可用</span>}
      {card.artifactId && card.kind === "implementation_plan" && !card.unavailable && card.status !== "pending" && review && <button type="button" onClick={() => review.comment(card)}>基于此版修订</button>}
      <a download={`${card.key.replaceAll(":", "-")}.md`}
        href={`data:text/markdown;charset=utf-8,${encodeURIComponent(card.content)}`}>导出</a>
    </div>
    {open && <MarkdownBlock content={card.content} streaming={false} />}
    {previous && <details>
      <summary>与上一版对照</summary>
      <div className="agent-work-compare">
        {[previous, card].map((version) => <div key={version.key}>
          <strong>{version.heading} v{version.revision}</strong><pre>{version.content}</pre>
        </div>)}
      </div>
    </details>}
    {card.status === "pending" && review && <ReviewButtons card={card} review={review} onComment={() => {
      const selection = window.getSelection();
      // Both endpoints must be inside this card.
      const quote = selection?.anchorNode && selection.focusNode &&
        cardRef.current?.contains(selection.anchorNode) && cardRef.current.contains(selection.focusNode);
      review.comment(card, quote ? selection?.toString().trim().slice(0, 1000) : undefined);
    }} />}
  </section>;
}

export function WorkPanel({ cards, pending, review }: {
  cards: WorkCard[];
  pending?: WorkCard;
  review: ReviewActions;
}) {
  const todos = cards.find((card) => card.kind === "todos");
  const current = todos?.todos.find((todo) => todo.status === "in_progress");
  const documents = cards.filter((card) => card.kind !== "todos");
  return <div className="agent-work" onClick={(event) => event.stopPropagation()}>
    {pending && <section className="agent-plan-review" aria-label="待审方案">
      <strong>待审方案 · {pending.title} <span className="agent-work-badge">v{pending.revision}</span></strong>
      <ReviewButtons card={pending} review={review} onComment={() => review.comment(pending)} />
    </section>}
    {cards.length > 0 && <details>
      <summary>{todos ? `${todos.heading}${current ? ` · ${current.content}` : ""}` : "工作产物"}</summary>
      <div className="agent-work-list">
        {todos?.todos.map((todo) => <div key={String(todo.id)}>
          {marks[String(todo.status)]} {String(todo.content)}{todo.reason ? ` · ${todo.reason}` : ""}
        </div>)}
        {documents.map((card, index) => <WorkDocument key={card.key} card={card} review={review} compact
          previous={documents.slice(index + 1).find((version) => version.group === card.group)} />)}
      </div>
    </details>}
  </div>;
}
