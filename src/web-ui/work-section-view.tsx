import { type createApi, PageFrame, type screensOf } from "./codex-navigation.js";
import { DisksPage } from "./disks/page.js";
import { HumanQuestionInbox } from "./human-question-inbox.js";
import { LogsConsole } from "./logs-console.js";
import { ResourcesPage } from "./resources/page.js";
import type { SessionViewCache } from "./fleet/view-cache.js";
import { ProgressScreen } from "./session-metadata.js";
import { WorkflowScreen } from "./workflow-screen.js";

type WorkSection = NonNullable<ReturnType<typeof screensOf>["work"]>;

export function WorkSectionView({ section, request, cache, scope }: { section: WorkSection; request: ReturnType<typeof createApi>; cache: SessionViewCache; scope: string }) {
  return <PageFrame section={section}>
    {section === "disks" ? <DisksPage request={request} />
      : section === "workflows" ? <WorkflowScreen />
      : section === "logs" ? <LogsConsole />
      : section === "questions" ? <HumanQuestionInbox request={request} />
      : section === "resources" ? <ResourcesPage request={request} />
      : <ProgressScreen cache={cache} scope={scope} />}
  </PageFrame>;
}
