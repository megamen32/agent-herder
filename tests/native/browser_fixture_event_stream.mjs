// Like the site: the request of a ChatGPT send is answered by an event stream that names the chat and the message. The page
// script of the bridge reads it, and what it emits (`conversation`, `prompt`) is the receipt of the send.
export function eventStream(response, send, receiptUnavailable) {
  if (!send) { response.writeHead(404, { "content-type": "application/json" }); return response.end("{}"); }
  const [user, assistant] = send.rows;
  response.writeHead(200, { "content-type": "text/event-stream" });
  const line = d => response.write("data: " + (typeof d === "string" ? d : JSON.stringify(d)) + "\n\n");
  line({ type: "resume_conversation_token", conversation_id: send.id });
  // A chat whose receipt is withheld (the scenarios of a lost receipt) never names its prompt either.
  if (!receiptUnavailable(send.id)) line({ type: "input_message", input_message: { id: user.id }, conversation_id: send.id });
  line({ p: "", o: "add", v: { message: { id: assistant.id, author: { role: "assistant" }, channel: "final", status: "finished_successfully",
    end_turn: true, content: { content_type: "text", parts: [assistant.text] } }, conversation_id: send.id } });
  line({ type: "message_stream_complete", conversation_id: send.id });
  line("[DONE]");
  return response.end();
}


// The fake page's request body is part of the network observer's receipt.
export function conversationRequestBody(chatId, result) {
  return { action: "next", conversation_id: chatId || null, fixture_chat: result.id,
    messages: result.withholdVisibleReceipt ? [] : [{ id: result.rows[0].id, author: { role: "user" }, content: { content_type: "text", parts: [result.rows[0].text] } }] };
}
