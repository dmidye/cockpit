// Usage-safety knobs.

// When a chat pane's live context (input + cache read + cache create for the
// last turn) reaches this fraction of the model's context window, Cockpit
// auto-injects `/compact` so the session resets instead of ramping toward the
// model ceiling. Headless `claude -p` does NOT auto-compact the way the
// interactive terminal does, so without this a long session re-pays for its
// entire (growing) context every turn.
//
// The threshold scales with the window: 200k -> 160k, 1M -> 800k. A fixed 160k
// would compact away the whole point of the 1M model, so we key off the actual
// window and leave ~20% headroom for the compaction turn itself. Auto-compact
// can still be toggled off per the user's choice (e.g. to use the full 1M).
export const AUTO_COMPACT_FRACTION = 0.8;

export function autoCompactThreshold(contextWindow) {
  return Math.round((contextWindow || 200000) * AUTO_COMPACT_FRACTION);
}

// Back-compat constant for the standard 200k window (160k).
export const AUTO_COMPACT_TOKENS = autoCompactThreshold(200000);
