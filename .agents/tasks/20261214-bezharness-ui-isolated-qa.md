# BezHarness isolated UI acceptance

- Candidate UI: `0556bffb2f31fb97e7a6554810aaf9fe21f8151c`; pinned UI: `50b320fea97486a65b2ae4efb12428919e6f2f19`.
- The old synthetic idle timestamp fell outside the 24-hour recent-session filter. Both browser scenarios saw the session, read its history, sent a synthetic message and saw its reply after using the current UTC time.
- Both complete launcher scenarios then timed out after 25 seconds on `session_resume`. The test launcher left its child stdout and stderr pipes unread while the browser exercised the UI.
- After draining child output continuously, the complete browser and resume scenario passed for the candidate in 8.10 seconds and the pinned UI in 7.25 seconds. This supports an isolated fixture pipe backpressure diagnosis; it does not prove a cause for the live session-list delay.
- The isolated trusted-peer and owner forward-auth regression passed in 2.36 seconds.
- Screenshots are reproducible temporary artifacts under `/srv/agent-scratch/.tmp/expiring/bezharness-ui-browser`, marked for expiry. No live service or access settings were changed.
- Next: publish the fixture fix on a clean current-main branch. Investigate the separate live `session_list` delay without repeating broad requests. An authenticated browser remains necessary for any later guarded public UI rollout.
