import { useState, useEffect } from 'react';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import * as engine from '../lib/engine';

const IMG_RE = /\.(png|jpe?g|gif|webp|bmp|heic|tiff?)$/i;
const baseName = (p) => p.split('/').pop();

export default function Composer({ pane, models, onSend, onStop, onPatch }) {
  const [text, setText] = useState('');
  const [attachments, setAttachments] = useState([]); // image file paths
  const running = pane.running;

  function addPaths(paths) {
    const imgs = (paths || []).filter((p) => typeof p === 'string' && IMG_RE.test(p));
    if (imgs.length) setAttachments((a) => [...a, ...imgs.filter((p) => !a.includes(p))]);
  }

  // Native (Tauri) file drag-drop anywhere on the window → attach any images.
  useEffect(() => {
    let unlisten;
    getCurrentWebview()
      .onDragDropEvent((event) => {
        if (event.payload?.type === 'drop') addPaths(event.payload.paths);
      })
      .then((f) => {
        unlisten = f;
      })
      .catch(() => {});
    return () => {
      if (unlisten) unlisten();
    };
  }, []);

  async function attachFile() {
    try {
      const p = await engine.pickImage();
      if (p) addPaths([p]);
    } catch {
      /* cancelled */
    }
  }

  async function shoot() {
    try {
      const p = await engine.captureScreenshot();
      if (p) addPaths([p]);
    } catch {
      /* cancelled / unavailable */
    }
  }

  function removeAttachment(path) {
    setAttachments((a) => a.filter((p) => p !== path));
  }

  function submit() {
    const t = text.trim();
    if (!t && !attachments.length) return;
    let msg = t;
    if (attachments.length) {
      const refs = attachments.join('\n');
      msg = (t ? t + '\n\n' : '') + `[Attached image(s) — view each with the Read tool:\n${refs}]`;
    }
    onSend(msg); // queues automatically if a turn is already running
    setText('');
    setAttachments([]);
  }

  function onKey(e) {
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      submit();
    }
  }

  const canSend = !!text.trim() || attachments.length > 0;

  return (
    <div className="composer">
      <div className="composer-controls">
        <select
          className="ctl"
          value={pane.model || ''}
          onChange={(e) => onPatch({ model: e.target.value })}
          title="Model"
        >
          <option value="">Default model</option>
          {(models || []).map((m) => (
            <option key={m.value} value={m.value}>
              {m.label}
            </option>
          ))}
        </select>
        <button className="composer-btn" onClick={shoot} title="Screenshot a region and attach it">
          📸
        </button>
        <button className="composer-btn" onClick={attachFile} title="Attach an image file">
          📎
        </button>
        <span className="yolo-badge" title="Sessions run with --dangerously-skip-permissions">
          ⚡ skip-permissions
        </span>
        <div className="spacer" />
        {running && (
          <button className="send stop" onClick={onStop}>
            ◼ Stop
          </button>
        )}
        <button className="send" onClick={submit} disabled={!canSend}>
          {running ? 'Queue ⏎' : 'Send ⏎'}
        </button>
      </div>

      {attachments.length > 0 && (
        <div className="attach-row">
          {attachments.map((p) => (
            <span className="attach-chip" key={p} title={p}>
              🖼 {baseName(p)}
              <button onClick={() => removeAttachment(p)} title="Remove">
                ×
              </button>
            </span>
          ))}
        </div>
      )}

      <textarea
        className="composer-input"
        value={text}
        placeholder={
          running
            ? 'Running… (you can queue your next message)'
            : 'Message Claude…   ⏎ send · ⇧⏎ newline · drag in / 📸 / 📎 to attach images'
        }
        onChange={(e) => setText(e.target.value)}
        onKeyDown={onKey}
        rows={3}
        spellCheck={false}
      />
    </div>
  );
}
