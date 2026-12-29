# TRAZ: a theory of agent work, derived from sessions and tested

Works on the copy of the sessions (`scripts/session_copy`), on the server that holds it. Nothing leaves it but the questions to the models, with everything key-shaped masked. Session text, readings and the catalogue stay out of this repository.

1. `stretch.py pick DIR/s 520 750` cuts the worst 110 steps out of the newest sessions, fair over model families and projects.
2. `reading.py DIR` holds every fifth stretch back and writes the questions; `ask.py DIR/read.jsonl DIR/read 4` asks them. An interrupted run goes on where it stopped, a used-up limit stops it.
3. `theory.py derive|assign|table|render DIR` makes the catalogue of situations and moves from the other four fifths and counts its cases per model family. `theory.py general DIR`, asked with `ask.py`, gives the general advice of the same length for the comparison; save its `value.text` as `DIR/general.md` before the first round of the test. The catalogue itself (`value` of the answer to `derive`) goes to `DIR/theory.json`.
4. The rounds of the test ask for the next move in a held-back case and let a judge compare it blind with what in fact helped: `try` (the situation retold), `go-on` (the raw record broken off inside the difficulty), `told` (a word from a watcher), `self` (from the model's own hand-over), `fresh` (the method on the cases it was not written from).
5. `evolve.py DIR ROUNDS AGENT JUDGE EDITOR` lets a model edit the method; an edit stays only when it scores better on cases that were not used for it.

A change of the wording counts only when it wins on many cases: with 100 cases the method seemed to help two models, with 377 cases of a third one there was no difference.
