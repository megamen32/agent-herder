import {createHash} from 'node:crypto';
import {readFile} from 'node:fs/promises';
import {Client, StreamableHTTPClientTransport} from '@modelcontextprotocol/client';

const name = 'chatgpt-completion-review-v1';
const source = await readFile(new URL('./chatgpt-completion-review.ts', import.meta.url), 'utf8');
const url = new URL(process.env.AGENT_HERDER_HTTP_URL);
const token = process.env.AGENT_HERDER_HTTP_TOKEN;
const instance = process.env.AGENT_HERDER_WORKFLOW_INSTANCE_REF;
const args = instance ? {name, instance_ref: instance} : {name};
const client = new Client({name: 'install-chatgpt-completion-review', version: '1.0.0'});
const transport = new StreamableHTTPClientTransport(url, token ? {authProvider: {token: async () => token}} : {});

async function call(tool, parameters, allowMissing = false) {
  const result = await client.callTool({name: tool, arguments: parameters});
  const body = result.structuredContent ?? JSON.parse(result.content[0]?.text ?? '{}');
  if (!result.isError) return body;
  if (allowMissing && body.code === 'workflow_not_found') return null;
  throw new Error(`${tool}: ${body.code ?? 'unknown outcome'}`);
}

const matches = result => result?.workflow?.name === name && result.workflow.source === source &&
  (result.workflow.triggers == null || result.workflow.triggers.length === 0);

try {
  await client.connect(transport);
  const existing = await call('workflow_get', args, true);
  if (existing && !matches(existing)) throw new Error('Different definition already exists; refusing to overwrite it.');
  if (!existing) await call('workflow_save', {...args, source});
  if (!matches(await call('workflow_get', args))) throw new Error('Workflow readback differs from the inert definition.');
  const sha256 = createHash('sha256').update(source).digest('hex');
  console.log(JSON.stringify({name, sha256, installed: !existing, triggers: [], waits_armed: false}));
} finally {
  await client.close();
}
