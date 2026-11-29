// Bundle against the checkout under test. Run a fresh process for each read.
const { readActiveInventory } = require('../../src/active-session-inventory.ts');
const { HumanStopStore } = require('../../src/human-stop-store.ts');
const { DeferredMessageStore } = require('../../src/deferred-messages.ts');
const { CodexDeliveryReceipts } = require('../../src/adapters/codex-delivery-receipts.ts');
const path = require('node:path');
async function run() {
  const stops = new HumanStopStore(path.join(process.env.HOME, '.local/state/agent-herder/human-stops.json'));
  const inbox = new DeferredMessageStore();
  const receipts = new CodexDeliveryReceipts();
  if (process.argv[2] === 'seed') {
    await stops.hold({harness:'chatgpt', id:'legacy-held'}, {id:'fixture-stop', at:new Date().toISOString(), reason:'interrupted'});
    await inbox.addActive('chatgpt', 'legacy-open', 'fixture-turn', 'pending-input', 'queued payload');
    await receipts.once('earlier-thread','earlier-input',async () => ({ok:true, admitted:true, nativeInputMessageId:'earlier-native-message'}));
  }
  const inventory = await readActiveInventory({hostId:'fixture'});
  if (inventory.hosts[0]?.state === 'unavailable') throw Error('TS inventory unavailable');
  const pending = await inbox.activeReceipt('chatgpt','legacy-open','pending-input');
  console.log(JSON.stringify({
    sessions: inventory.sessions.map(s => [s.harness,s.id]),
    held: await stops.isHeld('chatgpt','legacy-held'),
    newHeld: await stops.isHeld('chatgpt','new-session'),
    pending: pending?.activeTurn?.state, input:pending?.activeTurn?.inputId, message:pending?.message,
    earlier:(await receipts.find('earlier-thread','earlier-input'))?.nativeInputMessageId
  }));
}
run().catch(() => {process.exitCode=1;});
