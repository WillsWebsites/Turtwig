#!/usr/bin/env python3
# Claude plan limits for Turtwig's usage ring (usage.providers.anthropic.plan_command).
#
# Asks the Claude Code CLI itself, the way T3 Code does (a `get_usage` control request in stream-json
# mode), instead of calling api.anthropic.com/api/oauth/usage directly: that endpoint rate-limits
# frequent callers, while the CLI answers from its own session. No prompt is sent, so it uses no tokens.
# Writes the `rate_limits` object (five_hour, seven_day, limits[]...) to ~/.claude/oauth-usage-cache.json,
# the file Turtwig's claude_oauth plan reads. Exits non-zero, leaving the old file, if anything fails.
import json, os, select, shutil, subprocess, sys, time

CLAUDE = os.path.expanduser(os.environ.get("CLAUDE_BIN") or shutil.which("claude") or "~/.local/bin/claude")
OUT = os.path.expanduser("~/.claude/oauth-usage-cache.json")
args = [CLAUDE, "-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose",
        "--no-session-persistence", "--strict-mcp-config", "--setting-sources", "user"]
p = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, cwd=os.path.expanduser("~"))
for req in ({"subtype": "initialize"}, {"subtype": "get_usage"}):
    rid = "i1" if req["subtype"] == "initialize" else "u1"
    p.stdin.write(json.dumps({"type": "control_request", "request_id": rid, "request": req}) + "\n")
p.stdin.flush()
limits, deadline = None, time.time() + 25
try:
    while time.time() < deadline:
        r, _, _ = select.select([p.stdout], [], [], 1.0)
        if not r:
            continue
        line = p.stdout.readline()
        if not line:
            break
        try:
            o = json.loads(line)
        except ValueError:
            continue
        resp = o.get("response") or {}
        if o.get("type") == "control_response" and resp.get("request_id") == "u1":
            body = resp.get("response") or {}
            if body.get("rate_limits_available") and isinstance(body.get("rate_limits"), dict):
                limits = body["rate_limits"]
            break
finally:
    p.kill()
if not limits or "limits" not in limits:
    sys.exit(1)
tmp = OUT + ".tmp"
with open(tmp, "w") as f:
    json.dump(limits, f)
os.replace(tmp, OUT)
