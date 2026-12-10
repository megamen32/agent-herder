# DeepSeek answer readback evidence

## Regression checks

On the unmodified answer handling, these focused tests failed:

- `workflows::deepseek::tests::later_deepseek_answer_survives_reused_dom_position`: the later, different answer at the same DOM-derived ID returned `None`.
- `deepseek_workflow::tests::accepts_deepseek_code_block_ui_wrapper`: the observed `json / Copy / Download` prefix caused the valid protocol object to be rejected.

Both tests passed after this change. The cursor test also checks that neither a previously consumed answer nor an unanswered new prompt is consumed again. This discriminates the observed cursor collision from an early read of an old answer; it does not prove that every possible delivery-sequencing failure is fixed.

Review follow-up: `identical_turns_do_not_hide_a_new_answer_or_reconsume_the_old_one` was RED when two identical tool-result prompts received the same answer and GREEN after each delivered prompt gained a deterministic round discriminator. Tool results remain JSON, and rereading the same turn remains suppressed. The focused DeepSeek suite passed all 10 tests.

The native Codex/OpenCode recovery CI failure was compared with the unchanged `main` run at the PR base: both report `expected three independent native Codex proxy processes, got 4` in the same isolated recovery fixture. The PR run and base run did not pass that fixture; this comparison is not a claim that recovery CI is green.

## Isolated real DeepSeek run

Using a disposable Herder authority and the authorized Mac M1 browser, the model requested two independent reads in one batch, received both successful tool results, and in a later real turn requested the one allowlisted scratch-file write. Unlike the prior run, the audit showed no schema-correction events and advanced to the mutation plan. This proves answer readback through the write request, not full workflow acceptance.

The GPTAdmin relay returned `gptadmin_unauthorized` for the scratch-write attempt. The isolated Herder principal was `qa-answer`; the requested downstream capability was `shell_exec` on `shell:roomhacker-server-100`. The downstream authenticated principal was not exposed by the error. The relay maps both HTTP 401 and 403 to this code, so the exact HTTP status and missing grant are not known. The required route is the configured, generation-pinned GPTAdmin HTTPS relay with an accepted identity authorized for that target and capability; no particular permission change can be inferred from this receipt. The mutation receipt is UNKNOWN, and the scratch file was absent on readback. No retry or alternate execution was attempted; schema-final and exactly-once execution remain unproven.

The redacted local evidence and durable run receipt are at `/srv/storage/builds/herder/deepseek-answer.dtVWMw/qa/evidence.txt` and `wait.json` beside it. The prior run's visibly delivered UNKNOWN tool-results message was not replayed. No production configuration was changed.
