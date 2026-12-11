import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { projectColor, projectName } from '../lib/project';
import { ago, tabItems } from '../lib/tasks';

// What a tab's mark says: its session finished a turn, or asks you something,
// while you were not looking at it (attention.rs).
const MARK = {
  done: { label: 'ready', tip: (t) => `Finished ${t}, waiting for you` },
  needs: { label: 'needs you', tip: (t) => `Asked you something ${t} (a question or a permission)` },
};

// How far a press on a tab must move before it drags the tab instead of clicking.
const DRAG_PX = 5;
// A press on one of these starts no drag: each is a button of its own.
const NO_DRAG = '.tab-close, .tab-q, .tab-pr, .tab-edit';

// The session tabs, on their own row under the title bar: the row where the
// skills bar was. Each tab shows its project's dot (pulsing while its session
// works), its name, a "ready" or "needs you" mark when its session waits for you,
// the number of a question it asked you (questions.rs), and, when its session is
// on a PR, that PR as a badge. Drag a tab along the row to move it, as in a
// browser. Double-click a tab's title to rename it.
//
// Tabs whose sessions are one task (a handover tree on the Tasks board) share one
// tab once two or more of them are open: the task's name, how many sessions, and
// what any of them waits for you with. A click opens the list of them; pick one to
// see it. A task with one open session keeps a plain tab, which opens it. A session
// in the list is renamed with its pencil button, not a double-click.
export default function SessionTabs({
  panes,
  activePaneId,
  onSelect,
  onClose,
  onNew,
  onRename,
  onReorder,
  tabInfo,
  marks,
  busy,
  asks,
  onOpenQuestion,
  onOpenUrl,
}) {
  const [editingId, setEditingId] = useState(null);
  const [draft, setDraft] = useState('');
  // The task tab whose list is open: { key }.
  const [menu, setMenu] = useState(null);
  // What had focus before a list opened (a terminal, usually), to give it back.
  const returnFocus = useRef(null);

  // Moving a tab by dragging it: the tab follows the pointer and the others slide
  // aside to show where it will land; it lands when the button is let go, and
  // Escape puts it back. Pointer events rather than HTML5 drag and drop, so a
  // press that does not move stays a click and a double-click still renames. A
  // task's tab moves all of its sessions' tabs.
  // drag: { id (item key), order (item keys at the start), from, to, dx, rects, slot }.
  const [drag, setDrag] = useState(null);
  const stripRef = useRef(null);
  const tabEls = useRef(new Map());
  const swallowClick = useRef(false);
  // What had focus when a tab was last pressed, before the press took it.
  const pressFocus = useRef(null);

  const taskOf = {};
  for (const p of panes) {
    const t = tabInfo?.[p.paneId]?.task;
    if (t) taskOf[p.paneId] = t;
  }
  const items = tabItems(panes, taskOf);
  const latest = useRef({});
  latest.current = { items, onReorder };

  // A session's state as its tab shows it: `mark` when it waits for you (an open
  // question it asked says more than "ready", which it replaces; an open dialog
  // still shows as "needs you"), the questions it asked you, and whether it works.
  function stateOf(p) {
    const asked = asks?.[p.paneId] || [];
    const m = marks?.[p.paneId];
    const mark = m && MARK[m.why] && !(asked.length && m.why === 'done') ? m : null;
    return { mark, asked, working: p.running || (busy || []).includes(p.paneId) };
  }

  // The list closes when the view changes: picking a session in it does that,
  // and so does a tab opening elsewhere (a handover) or a page tab.
  useEffect(() => {
    setMenu(null);
  }, [activePaneId]);

  function closeMenu(restoreFocus) {
    setMenu(null);
    const el = returnFocus.current;
    if (restoreFocus && el && el.isConnected && typeof el.focus === 'function') {
      setTimeout(() => el.focus(), 0);
    }
  }
  function toggleMenu(key) {
    if (menu && menu.key === key) return closeMenu(true);
    // Pressing a task's tab while another's list is open: that list had focus,
    // and what had it before that one opened still gets it back.
    const el = pressFocus.current;
    if (el && el.isConnected && !(el.closest && el.closest('.task-menu'))) returnFocus.current = el;
    setMenu({ key });
  }

  function onPointerDown(e, key) {
    if (e.button !== 0 || editingId === key || e.target.closest(NO_DRAG)) return;
    const startX = e.clientX;
    // Pressing a tab takes focus from the terminal; a drag gives it back.
    const hadFocus = document.activeElement;
    pressFocus.current = hadFocus;
    let d = null; // the drag, once the press has moved far enough
    let cancelled = false;

    const begin = () => {
      const order = latest.current.items.map((x) => x.key);
      const from = order.indexOf(key);
      const rects = order.map((k) => tabEls.current.get(k)?.getBoundingClientRect());
      if (from < 0 || order.length < 2 || rects.some((r) => !r)) return null;
      const gap = parseFloat(getComputedStyle(stripRef.current).columnGap) || 0;
      document.body.classList.add('tab-dragging');
      setMenu(null);
      return { id: key, order, from, to: from, dx: 0, rects, slot: rects[from].width + gap };
    };
    // Where the tab is with the pointer `rawDx` from where it was pressed: kept
    // between the first and last tab, and landing past each tab whose middle it
    // has crossed.
    const place = (rawDx) => {
      const { rects, from } = d;
      const last = rects.length - 1;
      const dx = Math.max(
        rects[0].left - rects[from].left,
        Math.min(rects[last].right - rects[from].right, rawDx)
      );
      const mid = rects[from].left + rects[from].width / 2 + dx;
      let to = from;
      for (let i = from + 1; i <= last; i++) if (mid > rects[i].left + rects[i].width / 2) to = i;
      for (let i = from - 1; i >= 0; i--) if (mid < rects[i].left + rects[i].width / 2) to = i;
      return { ...d, dx, to };
    };
    const move = (ev) => {
      if (cancelled) return;
      if (!d) {
        if (Math.abs(ev.clientX - startX) < DRAG_PX) return;
        d = begin();
        if (!d) return finish();
      }
      d = place(ev.clientX - startX);
      setDrag(d);
    };
    const up = () => {
      if (d && !cancelled && d.to !== d.from) {
        // The items in their new order, then every tab in that order: a task's
        // tabs end up side by side.
        const keys = d.order.slice();
        const [moved] = keys.splice(d.from, 1);
        keys.splice(d.to, 0, moved);
        const byKey = new Map(latest.current.items.map((it) => [it.key, it]));
        latest.current.onReorder(keys.flatMap((k) => byKey.get(k)?.ids || []));
      }
      if (d) {
        // The click that ends a drag selects nothing.
        swallowClick.current = true;
        setTimeout(() => {
          swallowClick.current = false;
        }, 0);
        if (hadFocus && hadFocus !== document.body && hadFocus.isConnected) hadFocus.focus();
      }
      finish();
    };
    const key_ = (ev) => {
      if (ev.key !== 'Escape' || !d || cancelled) return;
      // Escape puts the tab back; it does not reach the terminal.
      ev.preventDefault();
      ev.stopPropagation();
      cancelled = true;
      document.body.classList.remove('tab-dragging');
      setDrag(null);
    };
    const finish = () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
      window.removeEventListener('pointercancel', up);
      window.removeEventListener('keydown', key_, true);
      document.body.classList.remove('tab-dragging');
      setDrag(null);
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
    // A cancelled pointer (the system took it) lands the tab where it is.
    window.addEventListener('pointercancel', up);
    window.addEventListener('keydown', key_, true);
  }

  // How far a tab sits from its place while a tab is dragged.
  function offset(key) {
    if (!drag) return 0;
    if (key === drag.id) return drag.dx;
    const i = drag.order.indexOf(key);
    if (i < 0) return 0;
    if (drag.from < drag.to && i > drag.from && i <= drag.to) return -drag.slot;
    if (drag.to < drag.from && i >= drag.to && i < drag.from) return drag.slot;
    return 0;
  }

  function startEdit(p, e) {
    e.stopPropagation();
    setEditingId(p.paneId);
    setDraft(p.title || '');
  }
  function commit() {
    if (editingId) {
      const t = draft.trim();
      if (t) onRename(editingId, t);
    }
    setEditingId(null);
  }
  function onKey(e) {
    if (e.key === 'Enter') {
      e.preventDefault();
      commit();
    } else if (e.key === 'Escape') {
      e.preventDefault();
      setEditingId(null);
    }
  }

  const refFor = (key) => (el) => {
    if (el) tabEls.current.set(key, el);
    else tabEls.current.delete(key);
  };

  function renderTab(p) {
    const { mark, asked, working } = stateOf(p);
    const shown = mark ? MARK[mark.why] : null;
    const when = mark ? ago(mark.sinceMs) : '';
    const tip = tabInfo?.[p.paneId]?.tooltip || p.title;
    return (
      <div
        key={p.paneId}
        ref={refFor(p.paneId)}
        className={
          'tab' +
          (p.paneId === activePaneId ? ' active' : '') +
          (shown ? ' wants-you ' + mark.why : asked.length ? ' asks' : '') +
          (drag && drag.id === p.paneId ? ' lifted' : '')
        }
        style={drag ? { transform: `translateX(${offset(p.paneId)}px)` } : undefined}
        onPointerDown={(e) => onPointerDown(e, p.paneId)}
        onClick={() => {
          if (!swallowClick.current) onSelect(p.paneId);
        }}
        title={shown ? `${shown.tip(when ? `${when} ago` : 'just now')}\n${tip}` : tip}
      >
        <span
          className={'tab-dot' + (working ? ' running' : '')}
          style={{ background: projectColor(p.cwd).dot }}
          title={working ? 'working' : ''}
        />
        {editingId === p.paneId ? (
          <input
            className="tab-edit"
            value={draft}
            autoFocus
            onChange={(e) => setDraft(e.target.value)}
            onKeyDown={onKey}
            onBlur={commit}
            onFocus={(e) => e.target.select()}
            onClick={(e) => e.stopPropagation()}
          />
        ) : (
          <span className="tab-title" onDoubleClick={(e) => startEdit(p, e)}>
            {p.title || 'Session'}
          </span>
        )}
        {shown && <span className={'tab-mark ' + mark.why}>{shown.label}</span>}
        {asked.length > 0 && (
          <QuestionBadge asked={asked} onOpenQuestion={onOpenQuestion} />
        )}
        {tabInfo?.[p.paneId]?.badge && (
          <PrBadge badge={tabInfo[p.paneId].badge} onOpenUrl={onOpenUrl} />
        )}
        <span
          className="tab-close"
          onClick={(e) => {
            e.stopPropagation();
            onClose(p.paneId);
          }}
          title="Close tab"
        >
          ×
        </span>
      </div>
    );
  }

  // A task's tab. What its sessions wait for you with adds up here, so a session
  // in the list is never waiting unseen: "2 ready", "needs you", a question badge.
  function renderGroup(it) {
    const states = it.panes.map(stateOf);
    const needs = states.filter((s) => s.mark && s.mark.why === 'needs').length;
    const done = states.filter((s) => s.mark && s.mark.why === 'done').length;
    const why = needs ? 'needs' : done ? 'done' : null;
    const n = needs || done;
    const label =
      why === 'needs' ? (n > 1 ? `${n} need you` : 'needs you') : n > 1 ? `${n} ready` : 'ready';
    const asked = states.flatMap((s) => s.asked).sort((a, b) => a.n - b.n);
    const working = states.some((s) => s.working);
    const on = it.panes.find((p) => p.paneId === activePaneId) || null;
    const part = on && (on.title || 'Session') !== it.task.title ? on.title || 'Session' : null;
    const open = !!menu && menu.key === it.key;
    const tip = [
      `Task: ${it.task.title}`,
      `${it.panes.length} open sessions. Click to pick one.`,
      ...it.panes.map((p, i) => `- ${p.title || 'Session'}${stateNote(states[i])}`),
    ].join('\n');
    return (
      <div
        key={it.key}
        ref={refFor(it.key)}
        data-task-tab={it.key}
        className={
          'tab tab-group' +
          (on ? ' active' : '') +
          (why ? ' wants-you ' + why : asked.length ? ' asks' : '') +
          (open ? ' open' : '') +
          (drag && drag.id === it.key ? ' lifted' : '')
        }
        style={drag ? { transform: `translateX(${offset(it.key)}px)` } : undefined}
        onPointerDown={(e) => onPointerDown(e, it.key)}
        onClick={() => {
          if (!swallowClick.current) toggleMenu(it.key);
        }}
        title={open ? '' : tip}
        aria-haspopup="menu"
        aria-expanded={open}
      >
        <span
          className={'tab-dot' + (working ? ' running' : '')}
          style={{ background: projectColor((on || it.panes[0]).cwd).dot }}
        />
        <span className="tab-title">
          <span className="tab-task">{it.task.title}</span>
          {part && (
            <>
              <span className="tab-task-sep">{'›'}</span>
              <span className="tab-task-part">{part}</span>
            </>
          )}
        </span>
        <span className="tab-count">{it.panes.length}</span>
        {why && <span className={'tab-mark ' + why}>{label}</span>}
        {asked.length > 0 && <QuestionBadge asked={asked} onOpenQuestion={onOpenQuestion} />}
        <svg className="tab-chevron" width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
          <path d="M2 3.5l3 3 3-3" fill="none" stroke="currentColor" strokeWidth="1.4" />
        </svg>
      </div>
    );
  }

  const menuItem = menu ? items.find((it) => it.key === menu.key && it.task) : null;
  // A task whose tabs closed down to one is a plain tab again: its list goes.
  useEffect(() => {
    if (menu && !menuItem) closeMenu(true);
  });

  return (
    <div className="session-tabs">
      <div
        className={'tabs' + (drag ? ' dragging' : '')}
        ref={stripRef}
        onScroll={() => menu && closeMenu(true)}
      >
        {items.map((it) => (it.task ? renderGroup(it) : renderTab(it.pane)))}
        <button
          className={'tab-new' + (panes.length === 0 ? ' labelled' : '')}
          onClick={onNew}
          title="New session"
        >
          {panes.length === 0 ? '+ New session' : '+'}
        </button>
      </div>
      {menuItem && (
        <TaskMenu
          key={menuItem.key}
          item={menuItem}
          anchor={tabEls.current.get(menuItem.key)}
          activePaneId={activePaneId}
          stateOf={stateOf}
          tabInfo={tabInfo}
          onPick={(paneId) => {
            // Picking the session already on screen changes no view, so the
            // terminal gets its focus back; another one's terminal takes it.
            if (paneId === activePaneId) closeMenu(true);
            else onSelect(paneId);
          }}
          onCloseTab={(paneId) => {
            // Closing the session on screen shows the next one in the task.
            const ids = menuItem.panes.map((p) => p.paneId);
            const i = ids.indexOf(paneId);
            onClose(paneId, ids[i + 1] || ids[i - 1] || null);
          }}
          onRename={onRename}
          onOpenQuestion={onOpenQuestion}
          onOpenUrl={onOpenUrl}
          onDismiss={closeMenu}
        />
      )}
    </div>
  );
}

// A session's state in a few words, for a task tab's tooltip.
function stateNote(s) {
  if (s.asked.length) return ` (Q${s.asked[0].n})`;
  if (s.mark) return ` (${MARK[s.mark.why].label})`;
  if (s.working) return ' (working)';
  return '';
}

// The list a task's tab opens: its open sessions, in the order they started,
// each showing what its tab would. Click one, or move with the arrow keys and
// press Enter, to see it. Escape, a click elsewhere or leaving the window closes
// it. Rename and close work here as on a tab, and the list stays open for them,
// except when the session on screen is closed: the next one in the task opens.
function TaskMenu({
  item,
  anchor,
  activePaneId,
  stateOf,
  tabInfo,
  onPick,
  onCloseTab,
  onRename,
  onOpenQuestion,
  onOpenUrl,
  onDismiss,
}) {
  const ref = useRef(null);
  const [pos, setPos] = useState(null);
  const [editingId, setEditingId] = useState(null);
  const [draft, setDraft] = useState('');
  const states = item.panes.map(stateOf);
  // It opens on the session that waits for you, else the one on screen.
  const [index, setIndex] = useState(() => {
    const wants = states.findIndex((s) => s.mark || s.asked.length);
    if (wants >= 0) return wants;
    return Math.max(0, item.panes.findIndex((p) => p.paneId === activePaneId));
  });
  const at = Math.min(index, item.panes.length - 1);
  // The rename in progress, kept in a ref too: ending one moves focus, which
  // blurs the input, and the blur must not end it a second time.
  const editRef = useRef(null);
  const latest = useRef({});
  latest.current = { onDismiss, draft, onRename, endEdit };

  function startEdit(p) {
    editRef.current = p.paneId;
    setEditingId(p.paneId);
    setDraft(p.title || '');
  }
  // keep: save the name typed (Enter, a click elsewhere); else drop it (Escape).
  // refocus: give the list its focus back, for its keys.
  function endEdit(keep, refocus = true) {
    const id = editRef.current;
    if (!id) return;
    editRef.current = null;
    const t = latest.current.draft.trim();
    if (keep && t) latest.current.onRename(id, t);
    setEditingId(null);
    if (refocus) ref.current?.focus();
  }

  // Under its tab, and inside the window. Measured on every render: the tab can
  // move or change width while the list is open. The first measure lands before
  // the screen is painted, so the list is never seen anywhere else. It must not
  // be hidden until then: a hidden element cannot take focus.
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el || !anchor || !anchor.isConnected) return;
    const r = anchor.getBoundingClientRect();
    const left = Math.round(Math.max(8, Math.min(r.left, window.innerWidth - el.offsetWidth - 8)));
    const top = Math.round(r.bottom);
    setPos((cur) => (cur && cur.left === left && cur.top === top ? cur : { left, top }));
  });

  useEffect(() => {
    ref.current?.focus();
    // A rename in progress is kept when the list closes, as on a tab.
    const onDown = (e) => {
      if (ref.current && ref.current.contains(e.target)) return;
      // Its own tab's click closes it.
      const tab = e.target.closest && e.target.closest('[data-task-tab]');
      if (tab && tab.dataset.taskTab === item.key) return;
      latest.current.endEdit(true, false);
      latest.current.onDismiss(false);
    };
    const onLeave = () => {
      latest.current.endEdit(true, false);
      latest.current.onDismiss(true);
    };
    document.addEventListener('pointerdown', onDown, true);
    window.addEventListener('blur', onLeave);
    window.addEventListener('resize', onLeave);
    return () => {
      document.removeEventListener('pointerdown', onDown, true);
      window.removeEventListener('blur', onLeave);
      window.removeEventListener('resize', onLeave);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    const el = ref.current && ref.current.querySelector('.task-menu-row.on');
    if (el) el.scrollIntoView({ block: 'nearest' });
  }, [at]);

  function onKey(e) {
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      setIndex(Math.min(at + 1, item.panes.length - 1));
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      setIndex(Math.max(at - 1, 0));
    } else if (e.key === 'Enter') {
      e.preventDefault();
      if (item.panes[at]) onPick(item.panes[at].paneId);
    } else if (e.key === 'Escape') {
      // Not on to the terminal, where Escape would interrupt the session.
      e.preventDefault();
      e.stopPropagation();
      onDismiss(true);
    }
  }

  return (
    <div
      className="task-menu"
      ref={ref}
      role="menu"
      tabIndex={-1}
      style={{ top: pos ? pos.top : 0, left: pos ? pos.left : 0 }}
      onKeyDown={onKey}
    >
      <div className="task-menu-head" title={item.task.title}>
        <span className="task-menu-task">{item.task.title}</span>
        <span className="task-menu-count">{item.panes.length} open</span>
      </div>
      <div className="task-menu-list">
        {item.panes.map((p, i) => {
          const st = states[i];
          const shown = st.mark ? MARK[st.mark.why] : null;
          const when = st.mark ? ago(st.mark.sinceMs) : '';
          const tip = tabInfo?.[p.paneId]?.tooltip || p.title;
          const badge = tabInfo?.[p.paneId]?.badge;
          const editing = editingId === p.paneId;
          return (
            <div
              key={p.paneId}
              className={
                'task-menu-row' +
                (i === at ? ' on' : '') +
                (p.paneId === activePaneId ? ' current' : '') +
                (shown ? ' wants-you ' + st.mark.why : st.asked.length ? ' asks' : '')
              }
              role="menuitem"
              onMouseEnter={() => setIndex(i)}
              onClick={() => {
                if (!editing) onPick(p.paneId);
              }}
              title={
                (p.paneId === activePaneId ? 'On screen\n' : '') +
                (shown ? `${shown.tip(when ? `${when} ago` : 'just now')}\n${tip}` : tip)
              }
            >
              <span
                className={'tab-dot' + (st.working ? ' running' : '')}
                style={{ background: projectColor(p.cwd).dot }}
              />
              {editing ? (
                <input
                  className="tab-edit task-menu-edit"
                  value={draft}
                  autoFocus
                  onChange={(e) => setDraft(e.target.value)}
                  onKeyDown={(e) => {
                    // The list's own keys stay out of the name being typed.
                    e.stopPropagation();
                    if (e.key === 'Enter') {
                      e.preventDefault();
                      endEdit(true);
                    } else if (e.key === 'Escape') {
                      e.preventDefault();
                      endEdit(false);
                    }
                  }}
                  onBlur={() => endEdit(true)}
                  onFocus={(e) => e.target.select()}
                  onClick={(e) => e.stopPropagation()}
                />
              ) : (
                <span className="task-menu-title">{p.title || 'Session'}</span>
              )}
              <span className="task-menu-folder" title={p.cwd}>
                {projectName(p.cwd)}
              </span>
              {shown && <span className={'tab-mark ' + st.mark.why}>{shown.label}</span>}
              {st.asked.length > 0 && (
                <QuestionBadge asked={st.asked} onOpenQuestion={onOpenQuestion} />
              )}
              {badge && <PrBadge badge={badge} onOpenUrl={onOpenUrl} />}
              <span
                className="task-menu-rename"
                title="Rename"
                onClick={(e) => {
                  e.stopPropagation();
                  startEdit(p);
                }}
              >
                <svg width="11" height="11" viewBox="0 0 12 12" aria-hidden="true">
                  <path
                    d="M8.2 1.6l2.2 2.2-6.3 6.3-2.8.6.6-2.8z"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="1.2"
                    strokeLinejoin="round"
                  />
                </svg>
              </span>
              <span
                className="tab-close"
                onClick={(e) => {
                  e.stopPropagation();
                  onCloseTab(p.paneId);
                }}
                title="Close tab"
              >
                ×
              </span>
            </div>
          );
        })}
      </div>
    </div>
  );
}

// The questions a session asked you, by number. A click opens the first on the
// Questions page instead of the tab.
function QuestionBadge({ asked, onOpenQuestion }) {
  return (
    <span
      className="tab-q"
      title={`${asked.map((a) => `Q${a.n}: ${a.question}`).join('\n')}\nClick to answer on the Questions page.`}
      onClick={(e) => {
        e.stopPropagation();
        onOpenQuestion(asked[0].n);
      }}
    >
      Q{asked[0].n}
      {asked.length > 1 ? ` +${asked.length - 1}` : ''}
    </span>
  );
}

// The PR a tab's session is on. A click opens it on GitHub instead of the tab.
function PrBadge({ badge, onOpenUrl }) {
  return (
    <span
      className={'tab-pr ' + badge.cls}
      title={badge.title}
      onClick={(e) => {
        e.stopPropagation();
        if (badge.url) onOpenUrl(badge.url);
      }}
    >
      {badge.text}
    </span>
  );
}
