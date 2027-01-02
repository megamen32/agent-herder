"""The smoke fixture's outbound send and correlated terminal receipt."""


def over_pace_result(send, read, request):
    handle = send(request)
    task_id = handle.get("taskId")
    if not task_id:
        raise AssertionError(f"over-limit send missing task: {handle}")
    task = read(task_id)
    if task.get("taskId") != task_id:
        raise AssertionError("over-limit task correlation")
    if task.get("status") != "completed":
        raise AssertionError("over-limit task status")
    return task["result"]
