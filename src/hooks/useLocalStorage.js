import { useState } from 'react';

// Tiny persisted-state hook. Lazily reads/parses on first render, writes on set.
export default function useLocalStorage(key, initial) {
  const [value, setValue] = useState(() => {
    try {
      const raw = window.localStorage.getItem(key);
      return raw != null ? JSON.parse(raw) : initial;
    } catch {
      return initial;
    }
  });

  const set = (v) => {
    setValue((prev) => {
      const next = typeof v === 'function' ? v(prev) : v;
      try {
        window.localStorage.setItem(key, JSON.stringify(next));
      } catch {
        /* ignore quota / private mode */
      }
      return next;
    });
  };

  return [value, set];
}
