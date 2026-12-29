type Request = <T>(path: string, init?: RequestInit) => Promise<T>;
type Dependencies = {permission: () => Promise<NotificationPermission>; workers: ServiceWorkerContainer; request: Request};
export function enableQuestionPush(keyValue: string, dependencies: Dependencies): Promise<void>;
export function disableQuestionPush(dependencies: Pick<Dependencies,"workers"|"request">): Promise<void>;
