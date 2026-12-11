import { useState } from 'react';
import ReactMarkdown from 'react-markdown';
import remarkGfm from 'remark-gfm';

function copyText(t) {
  if (!t) return;
  if (navigator.clipboard?.writeText) {
    navigator.clipboard.writeText(t).catch(() => fallbackCopy(t));
  } else {
    fallbackCopy(t);
  }
}
function fallbackCopy(t) {
  try {
    const ta = document.createElement('textarea');
    ta.value = t;
    ta.style.position = 'fixed';
    ta.style.opacity = '0';
    document.body.appendChild(ta);
    ta.select();
    document.execCommand('copy');
    document.body.removeChild(ta);
  } catch {
    /* ignore */
  }
}

function CopyButton({ text, className }) {
  const [done, setDone] = useState(false);
  return (
    <button
      className={className}
      title="Copy"
      onClick={(e) => {
        e.stopPropagation();
        copyText(text);
        setDone(true);
        setTimeout(() => setDone(false), 1200);
      }}
    >
      {done ? '✓' : '⧉'}
    </button>
  );
}

function extractText(node) {
  if (node == null) return '';
  if (typeof node === 'string' || typeof node === 'number') return String(node);
  if (Array.isArray(node)) return node.map(extractText).join('');
  if (node.props && node.props.children) return extractText(node.props.children);
  return '';
}

// Block code blocks get a copy button (inline code is untouched).
const mdComponents = {
  pre({ children }) {
    const text = extractText(children);
    return (
      <div className="code-wrap">
        <CopyButton text={text} className="code-copy" />
        <pre>{children}</pre>
      </div>
    );
  },
};

// Renders a single normalized display block.
export default function Message({ block, toolNames, onAnswer }) {
  switch (block.type) {
    case 'user-text':
      return (
        <div className="msg msg-user">
          <div className="bubble">{block.text}</div>
        </div>
      );

    case 'assistant-text':
      return (
        <div className="msg msg-assistant">
          {!block.streaming && <CopyButton text={block.text || ''} className="msg-copy" />}
          <div className={'md' + (block.streaming ? ' streaming' : '')}>
            <ReactMarkdown remarkPlugins={[remarkGfm]} components={mdComponents}>
              {block.text || ''}
            </ReactMarkdown>
          </div>
        </div>
      );

    case 'thinking':
      return (
        <details className="thinking">
          <summary>Thinking</summary>
          <pre>{block.text}</pre>
        </details>
      );

    case 'tool_use':
      if (block.name === 'AskUserQuestion' && block.input?.questions?.length) {
        return <AskQuestionCard questions={block.input.questions} onAnswer={onAnswer} />;
      }
      return (
        <details className="tool-card">
          <summary className="tool-head">
            <span className="tool-badge">tool</span>
            <span className="tool-name">{block.name}</span>
          </summary>
          {block.input != null && <pre className="tool-input">{prettyInput(block.input)}</pre>}
        </details>
      );

    case 'tool_result':
      // The headless CLI auto-errors AskUserQuestion with this exact string
      // before we can answer it; the interactive card above handles the
      // question, so drop the leftover noise.
      if (block.isError && (block.text || '').trim() === 'Answer questions?') return null;
      return (
        <details className={'tool-result' + (block.isError ? ' err' : '')}>
          <summary className="tool-result-head">
            {(toolNames && toolNames[block.forId]) || 'result'}
            {block.isError ? ' · error' : ''}
          </summary>
          {block.text ? <pre className="tool-result-body">{clip(block.text)}</pre> : null}
        </details>
      );

    case 'system':
      return <div className={'sys-note ' + (block.level || 'info')}>{block.text}</div>;

    default:
      return null;
  }
}

// Interactive renderer for the AskUserQuestion tool. The headless CLI can't
// collect the answer itself (it auto-errors the tool), so we render the
// options as buttons and send the choice back as the next chat message.
// Single question + single-select sends on click; anything else collects
// selections and sends via the button.
function AskQuestionCard({ questions, onAnswer }) {
  const qs = Array.isArray(questions) ? questions : [];
  const fast = qs.length === 1 && !qs[0]?.multiSelect;
  const [sel, setSel] = useState(() => qs.map(() => []));
  const [sent, setSent] = useState(false);

  function composed(selections) {
    if (fast) return (selections[0] && selections[0][0]) || '';
    return qs
      .map((q, i) => `${q.header || q.question || `Q${i + 1}`}: ${(selections[i] || []).join(', ')}`)
      .join('\n');
  }

  function submit(selections) {
    if (sent) return;
    const text = composed(selections);
    if (!text.trim()) return;
    setSent(true);
    if (onAnswer) onAnswer(text);
  }

  function pick(qi, label, multi) {
    if (sent) return;
    const next = sel.map((a) => a.slice());
    if (multi) {
      const at = next[qi].indexOf(label);
      if (at >= 0) next[qi].splice(at, 1);
      else next[qi].push(label);
    } else {
      next[qi] = [label];
    }
    setSel(next);
    if (fast) submit(next);
  }

  const ready = sel.every((a) => a.length > 0);

  return (
    <div className={'ask-card' + (sent ? ' answered' : '')}>
      <div className="ask-card-tag">question{qs.length > 1 ? 's' : ''}</div>
      {qs.map((q, qi) => (
        <div className="ask-q" key={qi}>
          {q.header && <div className="ask-q-header">{q.header}</div>}
          {q.question && <div className="ask-q-text">{q.question}</div>}
          <div className="ask-options">
            {(q.options || []).map((o, oi) => (
              <button
                key={oi}
                className={'ask-opt' + (sel[qi]?.includes(o.label) ? ' sel' : '')}
                disabled={sent}
                onClick={() => pick(qi, o.label, !!q.multiSelect)}
              >
                <span className="ask-opt-label">{o.label}</span>
                {o.description && <span className="ask-opt-desc">{o.description}</span>}
              </button>
            ))}
          </div>
        </div>
      ))}
      {sent ? (
        <div className="ask-done">✓ answer sent</div>
      ) : (
        !fast && (
          <button className="ask-send" disabled={!ready} onClick={() => submit(sel)}>
            Send answer{qs.length > 1 ? 's' : ''}
          </button>
        )
      )}
    </div>
  );
}

function prettyInput(input) {
  try {
    return typeof input === 'string' ? input : JSON.stringify(input, null, 2);
  } catch {
    return String(input);
  }
}

function clip(t, n = 4000) {
  t = t || '';
  return t.length > n ? t.slice(0, n) + `\n… (${t.length - n} more chars)` : t;
}
