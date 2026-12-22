// Loaded by h1 into every pi unit. Reports pi's own context estimate, and
// compacts at a turn boundary when h1 asks for it.
import { existsSync, rmSync, writeFileSync } from "node:fs";

export default function (pi: any) {
  const dir = process.env.H1_UNIT_DIR;
  if (!dir) return;
  const report = (ctx: any) => {
    const usage = ctx.getContextUsage?.();
    if (usage?.tokens != null) writeFileSync(`${dir}/context.json`, JSON.stringify(usage));
  };
  pi.on("message_end", (_event: any, ctx: any) => report(ctx));
  pi.on("turn_end", (_event: any, ctx: any) => {
    report(ctx);
    if (!existsSync(`${dir}/compact`)) return;
    rmSync(`${dir}/compact`, { force: true });
    ctx.compact({
      onComplete: () => {
        writeFileSync(`${dir}/compacted`, "ok");
        pi.sendUserMessage("Your context was compacted. Carry on with your objective.");
      },
      onError: (error: any) => writeFileSync(`${dir}/compacted`, String(error?.message ?? error)),
    });
  });
}
