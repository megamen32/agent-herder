type Row = Record<string, unknown>;
function object(value: unknown): Row {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw new Error('diagnosis_read_contract_invalid');
  return value as Row;
}

export async function readNoticePlaceDiagnosisMessages(input: {
  sessionRef: string; initial: unknown; admission: unknown;
  readPage(cursor: string): Promise<unknown>;
}): Promise<{ messages: Row[]; operationId: string; inputId: string; nativeReceiptId: string }> {
  if (!input.admission || typeof input.admission !== 'object' || Array.isArray(input.admission)) throw new Error('diagnosis_admission_unavailable');
  const admission = input.admission as Row;
  if (typeof admission.operationId !== 'string' || !admission.operationId.trim() || typeof admission.inputId !== 'string' || !admission.inputId || typeof admission.nativeReceiptId !== 'string' || !admission.nativeReceiptId) throw new Error('diagnosis_admission_unavailable');
  const nativeReceiptId = admission.nativeReceiptId;
  let kind = 'message', id = nativeReceiptId;
  if (nativeReceiptId.startsWith('ahap-receipt:v1:')) {
    const receipt = object(JSON.parse(nativeReceiptId.slice('ahap-receipt:v1:'.length)));
    if (!['message', 'turn'].includes(String(receipt.kind)) || typeof receipt.native_id !== 'string' || !receipt.native_id) throw new Error('diagnosis_receipt_unsupported');
    kind = String(receipt.kind); id = receipt.native_id;
  }
  const matches = (row: Row) => kind === 'message' ? row.id === id && row.role === 'user' : row.turnId === id;
  const rows = new Map<string, Row>(), visited = new Set<string>();
  let response = input.initial;
  for (let pageIndex = 0; pageIndex < 8; pageIndex++) {
    const root = object(response), page = object(root.page);
    if (root.session_ref !== input.sessionRef || !Array.isArray(page.messages)) throw new Error('diagnosis_page_binding_mismatch');
    for (const value of page.messages) {
      const row = object(value);
      if (typeof row.id !== 'string' || !row.id || typeof row.created !== 'number' || !Number.isFinite(row.created)) throw new Error('diagnosis_message_order_unavailable');
      const previous = rows.get(row.id);
      if (previous && JSON.stringify(previous) !== JSON.stringify(row)) throw new Error('diagnosis_message_snapshot_changed');
      rows.set(row.id, row);
    }
    if ([...rows.values()].some(matches) || page.next_cursor == null) break;
    if (typeof page.next_cursor !== 'string' || !page.next_cursor || visited.has(page.next_cursor)) throw new Error('diagnosis_message_cursor_invalid');
    visited.add(page.next_cursor);
    if (pageIndex === 7) break;
    response = await input.readPage(page.next_cursor);
  }
  const ordered = [...rows.values()].sort((a, b) => Number(a.created) - Number(b.created) || String(a.id).localeCompare(String(b.id)));
  const index = ordered.findIndex(matches);
  const messages = index < 0 ? [] : ordered.slice(index);
  const afterInitial = messages[0]?.role === 'user' ? messages.slice(1) : messages;
  if (afterInitial.some(row => row.role === 'user')) throw new Error('diagnosis_turn_superseded');
  return { messages, operationId: admission.operationId, inputId: admission.inputId, nativeReceiptId };
}
