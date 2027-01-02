"""The smoke fixture's outbound send and correlated terminal receipt."""


def is_unclaimed_none(result):
    body = result.get("structuredContent")
    return (result.get("isError") is True and isinstance(body, dict)
            and body.get("code") == "delivery_refused"
            and body.get("reason") == "not_claimed"
            and body.get("effect") == "none")


def read_result(send, read, request):
    handle = send(request)
    task_id = handle.get("taskId")
    if not task_id:
        # A refusal before a task exists is equally safe only with a definite
        # none-effect receipt; a missing or uncertain task stays a test failure.
        if is_unclaimed_none(handle):
            return handle
        raise AssertionError(f"over-limit send missing task: {handle}")
    task = read(task_id)
    if task.get("taskId") != task_id:
        raise AssertionError("over-limit task correlation")
    if task.get("status") != "completed":
        raise AssertionError("over-limit task status")
    return task["result"]


def over_pace_result(send, read, request):
    result = read_result(send, read, request)
    # Retry only a proved pre-handoff refusal, once, with the identical key and
    # arguments. A second refusal or unknown outcome is returned unaltered.
    if request.get("request_key") and is_unclaimed_none(result):
        return read_result(send, read, request)
    return result
