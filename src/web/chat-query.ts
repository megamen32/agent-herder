import type { chatFilters, ChatOptions } from "../chat-filters.js";
import type { SessionListSession } from "../web-ui/session-list.js";

/** The page projected by the Rust chat listing endpoint. The browser only consumes it. */
export type ChatPage = {
  sessions: SessionListSession[];
  total: number;
  nextCursor: string | null;
  options: ChatOptions;
  applied: ReturnType<typeof chatFilters>;
  counts: {
    total: number;
    working: number;
    waiting: number;
    byHarness: Array<{ harness: string; count: number }>;
  };
  warming: boolean;
  partial?: boolean;
};
