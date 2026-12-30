# TRAZ: a theory of agent work, derived from sessions and tested

Works on the copy of the sessions (`scripts/session_copy`), on the server that holds it. Nothing leaves it but the questions to the models, with everything key-shaped masked. Session text, readings and the catalogue stay out of this repository.

1. `stretch.py pick DIR/s 520 750` cuts the worst 110 steps out of the newest sessions, fair over model families and projects.
2. `reading.py DIR` holds every fifth stretch back and writes the questions; `ask.py DIR/read.jsonl DIR/read 4` asks them. An interrupted run goes on where it stopped, a used-up limit stops it.
3. `theory.py derive|assign|table|render DIR` makes the catalogue of situations and moves from the other four fifths and counts its cases per model family. `theory.py general DIR`, asked with `ask.py`, gives the general advice of the same length for the comparison; save its `value.text` as `DIR/general.md` before the first round of the test. The catalogue itself (`value` of the answer to `derive`) goes to `DIR/theory.json`.
4. The rounds of the test ask for the next move in a held-back case and let a judge compare it blind with what in fact helped: `try` (the situation retold), `go-on` (the raw record broken off inside the difficulty), `told` (a word from a watcher), `self` (from the model's own hand-over), `fresh` (the method on the cases it was not written from).
5. `evolve.py DIR ROUNDS AGENT JUDGE EDITOR` lets a model edit the method; an edit stays only when it scores better on cases that were not used for it.

## What the first run showed (29.12.2026)

- The catalogue pasted into the prompt helped none of five models. Naming the trouble is the hard part: with the situation retold, a model found the move that worked in about half of the cases; from the raw record in about one of ten.
- Going on from the model's own hand-over instead of the full record made it worse (Haiku 10 better, 30 worse; Sonnet 13 better, 23 worse).
- The method (five questions before the next move) made no sure difference on any model with many cases: Luna 40 better, 36 worse of 377; Terra 21 better, 25 worse of 381; Sonnet 39 better, 37 worse of 380; Haiku 61 better, 44 worse of 379, which may be chance.
- The wording that won the rounds of `evolve.py` on Luna, 20 to 2 on the held cases, lost on Terra with 381 cases, 27 to 51. An edited prompt belongs to the model it was tuned on.

So a change of the wording counts only when it wins on many cases and on the model that will use it.

## Where the archive comes from

The scheduled `agent-session-copy` collector retains native sessions on its
configured hosts, including sessions no one explicitly exports. The Herder
owner also copies finished conversations already observed in its v5 message
index into the same private corpus. A copy is eligible when the latest indexed
user/assistant message is a confirmed, nonempty final answer. The background
pass does not open chat pages or read a provider to fill gaps. Thus unobserved
turns, sources without finality evidence, and native tool records absent from
the index still need a native collector or an adapter observation.

Both producers use `index.sqlite`. `herder` in its `harness` column denotes
the normalized archive format; `meta.source` retains the actual harness,
host, instance, native ID, Herder session reference and observation revision.
`meta.coverage` distinguishes complete and partial indexed message histories;
neither implies a complete native trace. `session_copy.py read CORPUS KEY`
decompresses either format. TRAZ reads the normalized message records too;
its existing masking and case-selection rules still apply. The private
corpus is not a new MCP resource and never includes raw text in the logs.

On the owner that runs the corpus, set
`HERDER_SESSION_COPY_CORPUS=/srv/storage/archives/agent-sessions` in the
Herder service environment. The corpus must already exist and be private and
owned by the service user. An unset variable leaves isolated instances and
other owners untouched. No manual `session_export` is required. Explicit
exports still produce a separate bounded `.summary.json` beside the native
export.
