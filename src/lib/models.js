// Model picker options: the current lineup, merged with any models you've
// actually used (discovered from the usage scan) so the list stays accurate.

const CURRENT = [
  ['claude-opus-4-8', 'Opus 4.8'],
  ['claude-opus-4-8[1m]', 'Opus 4.8 · 1M'],
  ['claude-opus-4-7', 'Opus 4.7'],
  ['claude-opus-4-6', 'Opus 4.6'],
  ['claude-sonnet-4-6', 'Sonnet 4.6'],
  ['claude-haiku-4-5-20251001', 'Haiku 4.5'],
  ['claude-fable-5', 'Fable 5'],
];

export function prettyModelLabel(id) {
  let s = id
    .replace(/^claude-/, '')
    .replace(/\[1m\]$/i, '')
    .replace(/-\d{8}$/, ''); // drop a trailing date stamp
  const parts = s.split('-');
  const fam = parts.shift() || s;
  const ver = parts.join('.');
  const cap = fam.charAt(0).toUpperCase() + fam.slice(1);
  return ver ? `${cap} ${ver}` : cap;
}

export function buildModelOptions(stats) {
  const seen = new Set();
  const list = [];
  const add = (value, label) => {
    if (value && !seen.has(value)) {
      seen.add(value);
      list.push({ value, label });
    }
  };
  for (const [v, l] of CURRENT) add(v, l);
  for (const m of stats?.models || []) {
    const id = (m.model || '').replace(/\[1m\]$/i, '');
    if (id.startsWith('claude-') && !id.includes('synthetic')) add(id, prettyModelLabel(id));
  }
  return list;
}
