# Harness behavior checks

These opt-in checks use the real launch instructions, MCP server, and signed-in
Claude/Codex CLI. They consume subscription usage and do not run in the normal unit
suite. App mutation tools are disabled and each synthetic conversation is archived.
Run from the checkout, choosing an output folder outside it:

```
python3 bin/evals/harness_behavior.py --provider codex --out /tmp/turtwig-codex-evals
python3 bin/evals/harness_behavior.py --provider claude --cases runtime,designer,routine --out /tmp/turtwig-claude-evals
```

Cases exercise fresh runtime awareness, the designer's native-code role, ordinary
work without unnecessary app tooling, and continuity through process resume and a
user correction. Results and private diagnostic protocol traces stay in `--out`;
they can contain local paths and conversation content. Never commit those captures.
Use `--model`, `--cases`, and `--samples` to compare a prompt change against the same
model. One sample is a smoke check, not a statistical quality guarantee. Add cases
from actual failures and retain ordinary-work controls when changing instructions.

The normal `python3 -m unittest discover -s bin/tests` suite checks scope validation,
native protocol behavior, and rollback fault handling without calling paid models.
