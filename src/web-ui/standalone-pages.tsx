import * as React from "react";
import { LogsPage } from "./logs-console.js";
import { UnfinishedPage } from "./unfinished-work.js";

export { LOGS_PAGE_HREF, LOGS_NEW_TAB_LABEL } from "./logs-console.js";

/** Страницы со своим адресом, которые не поднимают рабочее место с чатами. */
export function standalonePage(search: string): React.ReactElement | null {
  switch (new URLSearchParams(search).get("page")) {
    case "logs": return <LogsPage />;
    case "unfinished": return <UnfinishedPage />;
    default: return null;
  }
}
