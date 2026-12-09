Read the request and the relevant code. Classify it as a question you can
answer or a change the Factory can build. Leave the worktree unchanged
except for your result file.

For a question, return the answer and route to `handoff`. For a change,
route to `spec` if the work is substantial, leaves behavior choices open,
or explicitly requests a spec. Route a small, well-defined fix to `implement`.
If the goal itself is unclear, use `ask` and include what you need to decide.
