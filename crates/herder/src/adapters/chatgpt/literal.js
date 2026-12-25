function typeChatGptLiteral(ticket, text) {
  // The site's editor sends typed text as markdown: `*.rs` leaves as `\*.rs`, an address leaves twice (`[x](x)`). Text that was
  // pasted it keeps as literal and sends as it is (pro100, 25.12). One paste of 5,000 characters becomes a file, so a long text
  // is pasted in pieces. `false` when nothing was typed: the caller may then type another way.
  const PIECE = 4000;
  const pieces = value => {
    const found = [];
    for (let at = 0; at < value.length;) {
      let end = Math.min(value.length, at + PIECE);
      if (end < value.length && /[\ud800-\udbff]/.test(value[end - 1])) end--; // never between the halves of one character
      found.push(value.slice(at, end));
      at = end;
    }
    return found;
  };
  if (globalThis.__herderCdpInsertTextTicket !== ticket) return false;
  const editor = document.activeElement;
  if (!editor?.isContentEditable) return false;
  // An editor that takes a paste itself cancels the event; no other one gets text from it.
  const paste = piece => {
    const clipboardData = new DataTransfer();
    clipboardData.setData('text/plain', piece);
    return !editor.dispatchEvent(new ClipboardEvent('paste', {clipboardData, bubbles: true, cancelable: true}));
  };
  const [first, ...rest] = pieces(text);
  if (!paste(first)) return false;
  rest.forEach(paste); // a piece that did not arrive is found by the check of the whole text before the click
  return true;
}
