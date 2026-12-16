import * as React from "react";
import { LogsConsole } from "./logs-console.js";

export const LOGS_PAGE_HREF = "/?page=logs";

// The old bookmark stays valid, but this document never mounts the chat workspace.
export function LogsPage(): React.ReactElement {
  return (
    <main className="logs-page">
      <nav className="logs-page-nav" aria-label="Навигация">
        <a className="quiet-button" href="/">← Чаты</a>
      </nav>
      <LogsConsole />
    </main>
  );
}
