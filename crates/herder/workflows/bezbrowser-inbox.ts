// Source-only, disabled example. No trigger is registered or consumer started.
// Requires a future mcpResource runtime; wait currently fails for this kind.
export default async function main(args: { target: string; browserId: string }) {
  return await bezbrowser.waitInbox(args.target, args.browserId);
}
