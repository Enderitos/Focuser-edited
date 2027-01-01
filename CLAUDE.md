See [AGENTS.md](AGENTS.md) for Focuser development instructions.

The [mandatory visual approval policy](AGENTS.md#mandatory-visual-approval-for-ui-work) applies to all UI work. Obtain explicit design approval before significant redesigns. Render each user-visible candidate on the exact commit through the existing native preview workflow, provide PNG artifacts and motion evidence where applicable, and stop for explicit visual approval before packaging, publishing or releasing. Passing tests alone does not grant visual approval. Follow the linked policy for coverage, rerenders, reporting and CI polling.

## CI and quota efficiency

- After pushing a commit that triggers GitHub Actions, report the commit SHA and workflow link, then end the turn immediately.
- Never wait for, monitor, or repeatedly poll GitHub Actions.
- Do not use sleep loops, `gh run watch`, or repeated workflow status queries.
- The user will check CI manually and provide the results.
- Investigate workflow failures only when explicitly requested.
- Do not dispatch duplicate workflows.
- Exceptions require explicit user authorization for the current task only.
