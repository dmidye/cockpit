#!/usr/bin/env python3
"""Per-turn token accounting for the chat-burn experiment.

Measures BOTH arms in one identical format so they're directly comparable:

  # App chat mode (reads ~/.claude-cockpit/usage.jsonl written by the engine)
  python3 analyze-usage.py
  python3 analyze-usage.py --tail 20

  # Vanilla terminal arm (reads a Claude transcript on disk)
  python3 analyze-usage.py --session <session-id>
  python3 analyze-usage.py --transcript /path/to/<id>.jsonl
  python3 analyze-usage.py --latest-terminal   # newest entrypoint=cli,typed session

For each turn it prints: billed model calls, the biggest context read that turn,
total billed tokens, output tokens, and a running total. Compare the two arms'
totals + context/turn for the SAME prompt script.
"""
import json, os, sys, glob

LOG = os.path.expanduser("~/.claude-cockpit/usage.jsonl")
PROJECTS = os.path.expanduser("~/.claude/projects")

def fields(u):
    g = lambda k: int(u.get(k, 0) or 0)
    inp, cc, cr, out = g("input_tokens"), g("cache_creation_input_tokens"), g("cache_read_input_tokens"), g("output_tokens")
    return inp, cc, cr, out

def turns_from_applog(tail):
    if not os.path.exists(LOG):
        print(f"No app log yet at {LOG}\nRelaunch the rebuilt app, run a chat session, then re-run.")
        return None, None
    out = {}
    cur = {}
    def fresh(): return dict(calls=0, billed=0, out=0, inp=0, cc=0, cr=0, maxctx=0, cost=0, respawn=False, compact=False, subtype=None)
    for line in open(LOG, errors="ignore"):
        line = line.strip()
        if not line: continue
        try: e = json.loads(line)
        except: continue
        pane = e.get("pane", "?"); ev = e.get("event"); c = cur.setdefault(pane, fresh())
        if ev == "spawn": c["respawn"] = True
        elif ev == "compact_boundary": c["compact"] = True
        elif ev == "assistant":
            c["calls"] += 1; c["billed"] += e.get("billed", 0); c["out"] += e.get("out", 0)
            c["inp"] += e.get("in", 0); c["cc"] += e.get("cc", 0); c["cr"] += e.get("cr", 0)
            c["maxctx"] = max(c["maxctx"], e.get("ctx", 0))
        elif ev == "result":
            c["cost"] = e.get("cost_usd") or 0; c["subtype"] = e.get("subtype")
            out.setdefault(pane, []).append(c); cur[pane] = fresh()
    # Append any in-flight turn (agentic round-trips with no result event yet) so
    # a running heavy task is visible instead of hidden until it finishes.
    for pane, c in cur.items():
        if c["calls"]:
            c["subtype"] = "IN-PROGRESS"
            out.setdefault(pane, []).append(c)
    return out, "app-chat log"

def turns_from_transcript(path):
    """Group a transcript into turns: assistant calls between user prompts."""
    turns = []
    cur = None
    def fresh(): return dict(calls=0, billed=0, out=0, inp=0, cc=0, cr=0, maxctx=0, cost=0, respawn=False, compact=False, subtype=None)
    for line in open(path, errors="ignore"):
        try: v = json.loads(line)
        except: continue
        t = v.get("type")
        if t == "user" and v.get("message"):
            # a real user prompt (not a tool_result-only user turn) starts a turn
            content = v.get("message", {}).get("content")
            is_prompt = isinstance(content, str) or (isinstance(content, list) and any(
                isinstance(b, dict) and b.get("type") == "text" for b in content))
            if is_prompt:
                if cur and cur["calls"]: turns.append(cur)
                cur = fresh()
        elif t == "system" and v.get("subtype") == "compact_boundary":
            if cur: cur["compact"] = True
        elif t == "assistant":
            if cur is None: cur = fresh()
            u = v.get("message", {}).get("usage")
            if u:
                inp, cc, cr, out = fields(u)
                cur["calls"] += 1; cur["billed"] += inp + cc + cr + out
                cur["out"] += out; cur["maxctx"] = max(cur["maxctx"], inp + cc + cr)
                cur["inp"] += inp; cur["cc"] += cc; cur["cr"] += cr
    if cur and cur["calls"]: turns.append(cur)
    return {os.path.basename(path): turns}, f"transcript {os.path.basename(path)}"

def find_session(sid):
    for f in glob.glob(PROJECTS + "/**/*.jsonl", recursive=True):
        if os.path.basename(f) == sid + ".jsonl": return f
    return None

def latest_terminal():
    best = None; bestm = -1
    for f in glob.glob(PROJECTS + "/**/*.jsonl", recursive=True):
        ep = ps = None
        for line in open(f, errors="ignore"):
            if '"entrypoint"' not in line: continue
            try: v = json.loads(line)
            except: continue
            ep = v.get("entrypoint"); ps = v.get("promptSource")
            if ep: break
        if ep == "cli" and ps == "typed":
            m = os.path.getmtime(f)
            if m > bestm: bestm, best = m, f
    return best

# Cost weights in INPUT-token equivalents: cache_read 0.10x, cache_creation 1.25x,
# output ~5x (Opus output is ~5x input). Raw 'billed' sums all four at face value,
# which overcounts cache reads ~10x — wEquiv is the honest cost / subscription-usage
# proxy. cr% is the cache-read share of context (higher = warmer cache = cheaper).
def weighted(t):
    return t.get("inp", 0) + 1.25 * t.get("cc", 0) + 0.10 * t.get("cr", 0) + 5.0 * t.get("out", 0)
def cr_share(t):
    ctx = t.get("inp", 0) + t.get("cc", 0) + t.get("cr", 0)
    return (t.get("cr", 0) / ctx * 100) if ctx else 0.0

def render(panes, label, tail):
    if panes is None: return
    grand_billed = grand_cost = grand_w = 0
    for pane, turns in panes.items():
        print(f"\n=== {label} — {pane} — {len(turns)} turns ===")
        print(f"{'turn':>4} {'calls':>5} {'maxCtx':>9} {'billed':>11} {'wEquiv':>11} {'cr%':>5} {'out':>7} {'cost$':>8} {'cumW':>12}  flags")
        cumw = 0
        for i, t in enumerate(turns, 1):
            cumw += weighted(t)
            if tail and i <= len(turns) - tail: continue
            flags = []
            if t["respawn"]: flags.append("RESPAWN")
            if t["compact"]: flags.append("COMPACT")
            if t.get("subtype") not in (None, "success"): flags.append(str(t["subtype"]))
            cost = f"{t.get('cost',0):>8.3f}" if t.get("cost") else f"{'-':>8}"
            print(f"{i:>4} {t['calls']:>5} {t['maxctx']:>9,} {t['billed']:>11,} {weighted(t):>11,.0f} {cr_share(t):>4.0f}% {t['out']:>7,} {cost} {cumw:>12,.0f}  {' '.join(flags)}")
        pb = sum(t["billed"] for t in turns); pc = sum(t.get("cost", 0) for t in turns)
        pw = sum(weighted(t) for t in turns)
        avg = sum(t["maxctx"] for t in turns) // max(len(turns), 1)
        tot_ctx = sum(t.get("inp", 0) + t.get("cc", 0) + t.get("cr", 0) for t in turns)
        crs = (sum(t.get("cr", 0) for t in turns) / tot_ctx * 100) if tot_ctx else 0.0
        grand_billed += pb; grand_cost += pc; grand_w += pw
        print(f"  total: {pb:,} raw billed | {pw:,.0f} wEquiv (cost proxy) | cache-read {crs:.0f}%" + (f" | ${pc:.3f}" if pc else "") + f" | avg ctx/turn {avg:,}")
    print(f"\n>>> {label} GRAND TOTAL: {grand_billed:,} raw billed | {grand_w:,.0f} wEquiv" + (f" | ${grand_cost:.2f}" if grand_cost else ""))

def main():
    a = sys.argv[1:]
    tail = None
    if "--tail" in a:
        try: tail = int(a[a.index("--tail") + 1])
        except: tail = 30
    if "--session" in a:
        f = find_session(a[a.index("--session") + 1])
        if not f: print("session not found"); return
        render(*turns_from_transcript(f), tail)
    elif "--transcript" in a:
        render(*turns_from_transcript(a[a.index("--transcript") + 1]), tail)
    elif "--latest-terminal" in a:
        f = latest_terminal()
        if not f: print("no typed-terminal session found"); return
        print(f"(latest typed-terminal session: {f})")
        render(*turns_from_transcript(f), tail)
    else:
        render(*turns_from_applog(tail), tail)

if __name__ == "__main__":
    main()
