// Loaded by h1 into every pi unit. Reports how full the context is, and
// compacts at a turn boundary when h1 asks for it.
import { existsSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { buildSessionContext, estimateTokens } from "@earendil-works/pi-coding-agent";

export default function (pi: any) {
  const dir = process.env.H1_UNIT_DIR;
  if (!dir) return;
  // The scope's shared tool servers, if the plan gave this production any.
  for (const name of (process.env.H1_MCP ?? "").split(",").filter(Boolean)) {
    pi.registerMcpServer(name, {
      url: `${process.env.H1_MCP_URL}/${name}`,
      headers: { Authorization: `Bearer ${process.env.H1_MCP_TOKEN}` },
      exposure: "direct",
    });
  }
  // pi has no figure after a compaction until a provider reports usage, and
  // some never do. Then count the messages the model is being sent.
  const count = (ctx: any) => {
    const sm = ctx.sessionManager;
    const { messages } = buildSessionContext(sm.getEntries(), sm.getLeafId());
    const system = (ctx.getSystemPrompt?.() ?? "").length / 4;
    return Math.ceil(messages.reduce((n: number, m: any) => n + estimateTokens(m), system));
  };
  const report = (ctx: any) => {
    const tokens = ctx.getContextUsage?.()?.tokens ?? count(ctx);
    writeFileSync(`${dir}/context.json`, JSON.stringify({ tokens }));
  };
  // Pinned to the front of the system prompt, which is resent when the message
  // that first carried the objective no longer is.
  pi.on("before_agent_start", (event: any) => {
    const brief = readFileSync(`${dir}/brief`, "utf8");
    return { systemPrompt: `Your objective for this whole session:\n${brief}\n\n${event.systemPrompt}` };
  });
  // A reply that fails leaves pi idle at its prompt. Ask again twice, then tell
  // h1 the provider is in trouble instead of sitting until the stall limit.
  let failed: string | undefined;
  let failures = 0;
  pi.on("agent_end", (event: any) => {
    const last = event.messages.findLast((m: any) => m.role === "assistant");
    failed = last?.stopReason === "error" ? (last.errorMessage ?? "reply failed") : undefined;
  });
  pi.on("agent_settled", () => {
    if (!failed) {
      failures = 0;
    } else if (++failures > 2) {
      writeFileSync(`${dir}/trouble`, failed);
    } else {
      setTimeout(
        () => pi.sendUserMessage("That reply did not arrive. Carry on with the next unfinished step."),
        5_000 * failures,
      );
    }
  });
  pi.on("message_end", (_event: any, ctx: any) => report(ctx));
  pi.on("turn_end", (_event: any, ctx: any) => {
    report(ctx);
    if (!existsSync(`${dir}/compact`)) return;
    rmSync(`${dir}/compact`, { force: true });
    const brief = readFileSync(`${dir}/brief`, "utf8");
    ctx.compact({
      customInstructions: `The work continues after this. Keep this objective, and list every step already finished:\n${brief}`,
      onComplete: (result: any) => {
        writeFileSync(`${dir}/compacted`, "ok");
        report(ctx);
        // The progress goes in the message itself: a provider with a small window
        // (Muse resends at most 15,000 characters) would drop pi's summary.
        pi.sendUserMessage(
          "Your context was compacted. This is the same job, partly done. Do the next " +
            "unfinished step, not the first one, and do not go looking for your task.\n\n" +
            `Your objective:\n${brief}\n\n` +
            `Where you had got to:\n${String(result?.summary ?? "").slice(0, 5000)}`,
        );
      },
      onError: (error: any) => writeFileSync(`${dir}/compacted`, String(error?.message ?? error)),
    });
  });
}
