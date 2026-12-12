import assert from "node:assert/strict";
import { test } from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { AgentConversationTimeline, buildToolExecutionIndex, type AgentEvent } from "./agent-view";
import { approvalCommand, parseWorkCommand, workCards } from "./work-panel";

const ticket = "12345678-1234-1234-1234-123456789012";

test("work history keeps plan revisions and only the last successful list per task", () => {
  const events: AgentEvent[] = [];
  function add(
    name: string,
    work_id: string,
    revision: number,
    failed = false,
  ) {
    const callId = String(events.length);
    events.push({
      id: callId,
      invocationId: "inv",
      author: "assistant",
      partial: false,
      parts: [
        {
          type: "tool_call",
          name,
          callId,
          args:
            name === "write_artifact"
              ? {
                  type: "implementation_plan",
                  title: "测试",
                  content: "# 正文",
                }
              : { todos: [{ id: "1", content: "验证", status: "completed" }] },
        },
        {
          type: "tool_result",
          name,
          callId,
          result: failed
            ? { error: "failed" }
            : {
                work_id,
                file_path: `/测试 files/v${revision}.md`,
                revision,
                approval: name === "write_artifact" ? approvalCommand(ticket, "") : "",
              },
        },
      ],
    });
  }
  add("update_todos", "a", 1);
  add("write_artifact", "b", 1);
  add("write_artifact", "b", 2);
  add("update_todos", "b", 1);
  add("update_todos", "b", 2);
  add("update_todos", "b", 3, true);
  const cards = workCards(buildToolExecutionIndex(events), events);
  assert.deepEqual(
    cards.map((c) => c.key),
    [
      "b:todos:2",
      "b:implementation_plan:2",
      "b:implementation_plan:1",
      "a:todos:1",
    ],
  );
  assert.equal(cards[1].approval, approvalCommand(ticket, ""));
  assert.equal(cards[2].latest, false);
  assert.deepEqual(cards.slice(1, 3).map(c => c.path), ["/测试 files/v2.md", "/测试 files/v1.md"]);
  assert.equal(cards[1].status, "pending");
  assert.equal(cards[2].status, "history");
  const html = renderToStaticMarkup(createElement(AgentConversationTimeline, {
    events, toolExecutions: buildToolExecutionIndex(events), lastUserIndex: -1,
    onImageOpen: () => {},
  }));
  assert.match(html, /agent-work-document/);
  assert.match(html, /待审阅/);
  assert.match(html, /历史版本/);
  assert.equal(html.match(/<h1[^>]*>正文<\/h1>/g)?.length, 1);
  assert.doesNotMatch(html, /write_artifact|12345678-1234-1234-1234-123456789012/);
  function replayCommand(text: string) {
    const withCommand: AgentEvent[] = [...events, {
      id: "7", author: "user", partial: false, parts: [{ type: "text", text }],
    }];
    return workCards(buildToolExecutionIndex(withCommand), withCommand);
  }
  const afterCommand = (text: string) => replayCommand(text).find((card) => card.kind === "implementation_plan")!;
  for (const command of ["/keep", `/keep ${ticket}`]) {
    const kept = replayCommand(command);
    assert.equal(kept.some((card) => card.kind === "todos"), false);
    assert.equal(kept[0].status, "kept");
    assert.equal(kept[0].content, "# 正文");
  }
  const staleKeep = replayCommand("/keep aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
  assert.equal(staleKeep[0].kind, "todos");
  assert.equal(staleKeep[1].status, "pending");
  assert.equal(afterCommand(approvalCommand(ticket, "执行附注")).status, "approved");
  assert.equal(afterCommand(`/keep ${ticket}`).status, "kept");
  assert.equal(afterCommand("/keep").approval, "");
  assert.equal(afterCommand("/plan 新需求").status, "history");
  assert.equal(afterCommand("/approve aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").status, "pending");
});

test("work commands hide their ticket and preserve multiline notes", () => {
  assert.equal(approvalCommand(ticket, "  "), `/approve ${ticket}`);
  const approved = parseWorkCommand(approvalCommand(ticket, "  附注\n第二行  "));
  assert.equal(approved?.body, "附注\n第二行");
  assert.equal(approved?.label, "✓ 已批准实施方案，开始执行");
  const kept = parseWorkCommand(`/keep ${ticket}`);
  assert.equal(kept?.body, "");
  assert.equal(kept?.label, "已仅保留实施方案，退出计划模式");
  assert.equal(parseWorkCommand("/keep")?.kind, "keep");
  assert.equal(parseWorkCommand("/plan 新需求")?.body, "新需求");
  assert.equal(parseWorkCommand("/plan")?.body, "进入 Plan 模式");
  assert.equal(parseWorkCommand("/approve invalid"), null);
  assert.equal(parseWorkCommand(`/keep ${ticket} extra`), null);
  const events: AgentEvent[] = [{
    id: "note", author: "user", partial: false,
    parts: [{ type: "text", text: approvalCommand(ticket, "执行附注") }],
  }];
  const html = renderToStaticMarkup(createElement(AgentConversationTimeline, {
    events, toolExecutions: buildToolExecutionIndex(events), lastUserIndex: 0,
    onImageOpen: () => {},
  }));
  assert.match(html, /已批准实施方案，开始执行/);
  assert.match(html, /执行附注/);
  assert.ok(!html.includes(ticket));
});
