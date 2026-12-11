// Project identity helpers: a short name + a deterministic color per working dir,
// so the same repo always gets the same tag/dot color across the UI.

export function projectName(cwd) {
  if (!cwd) return 'untitled';
  const parts = cwd.replace(/\/+$/, '').split('/');
  return parts[parts.length - 1] || cwd;
}

// FNV-1a hash → stable hue.
function hashHue(s) {
  let h = 2166136261;
  for (let i = 0; i < s.length; i++) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return (h >>> 0) % 360;
}

export function projectColor(cwd) {
  const hue = hashHue(cwd || '');
  return {
    fg: `hsl(${hue}, 70%, 78%)`,
    bg: `hsla(${hue}, 55%, 22%, 0.55)`,
    border: `hsla(${hue}, 55%, 50%, 0.5)`,
    dot: `hsl(${hue}, 65%, 62%)`,
  };
}
