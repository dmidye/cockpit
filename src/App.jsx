import { useEffect, useRef, useState, useCallback, useMemo } from 'react';
import { listen } from '@tauri-apps/api/event';
import TitleBar from './components/TitleBar';
import Sidebar from './components/Sidebar';
import SessionView from './components/SessionView';
import TerminalSession from './components/TerminalSession';
import Dashboard from './components/Dashboard';
import SessionsBoard from './components/SessionsBoard';
import TasksBoard from './components/TasksBoard';
import QuestionsBoard from './components/QuestionsBoard';
import Worklog from './components/Worklog';
import SessionTabs from './components/SessionTabs';
import SkillArgsDialog from './components/SkillArgsDialog';
import useLocalStorage from './hooks/useLocalStorage';
import {
  reducePane,
  newPane,
  transcriptToBlocks,
  deriveTitle,
  handoverTitle,
} from './lib/events';
import { buildModelOptions } from './lib/models';
import { autoCompactThreshold } from './lib/config';
import { projectName } from './lib/project';
import { workOf, prKey, branchKey, shortRepo, prStateOf } from './lib/tasks';
import { wantsYou, asksByPane } from './lib/questions';
import * as engine from './lib/engine';

// Today as the work log means it: the local calendar day, not a UTC one.
function localToday() {
  const d = new Date();
  const p = (n) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
}

export default function App() {
  const [panes, setPanes] = useState([]);
  const [activePaneId, setActivePaneId] = useState(null);
  const [sessions, setSessions] = useState([]);
  const [loadingSessions, setLoadingSessions] = useState(false);
  const [skills, setSkills] = useState([]);
  const [pendingSkill, setPendingSkill] = useState(null);
  const [home, setHome] = useState('');
  const [stats, setStats] = useState(null);
  const [limits, setLimits] = useState(null);
  const [loadingStats, setLoadingStats] = useState(false);
  // Which home view the title-bar tiles pick between (shown when no tab is
  // active): the usage dashboard, the live-sessions board, or the work log.
  const [homeView, setHomeView] = useState('usage');
  const [live, setLive] = useState([]);
  const [loadingLive, setLoadingLive] = useState(true);
  // Tasks: handover trees of sessions, and GitHub's state for their PRs, by key
  // ("owner/name#123", "owner/name@branch").
  const [tasks, setTasks] = useState([]);
  const [loadingTasks, setLoadingTasks] = useState(true);
  const [prInfo, setPrInfo] = useState({ prs: {}, branches: {}, error: null });
  // Work log: the day being looked at, that day's entries, and the list of days
  // that have anything in them (the picker). `logDate` is a plain local
  // "YYYY-MM-DD" throughout — see Worklog.jsx on why it never becomes a Date.
  const [logDate, setLogDate] = useState(localToday);
  const [logDay, setLogDay] = useState(null);
  const [logDays, setLogDays] = useState([]);
  const [loadingLog, setLoadingLog] = useState(false);
  // True while the model is writing the day up (a single `claude -p` turn).
  const [writingLog, setWritingLog] = useState(false);
  // macOS has blocked ~/Desktop for Cockpit, so tabs working there fail with
  // EPERM until a relaunch. Reported by Rust's updater (updates.rs).
  const [desktopBlocked, setDesktopBlocked] = useState(false);
  // The tabs waiting for you (a finished turn, or a question) and the terminal
  // tabs whose session is working. Kept by Rust, which also sets the dock badge
  // (attention.rs).
  const [attention, setAttention] = useState({ marks: {}, busy: [] });
  // The questions sessions filed for you (cockpit-ask), each with where its
  // answer goes now. Kept by Rust, which types the answers (questions.rs).
  const [questions, setQuestions] = useState({ questions: [], error: null });
  // A question to bring into view on the Questions page: { n, at }.
  const [questionFocus, setQuestionFocus] = useState(null);

  const [lastCwd, setLastCwd] = useLocalStorage('cockpit.lastCwd', '');
  const [model, setModel] = useLocalStorage('cockpit.model', '');
  const [permissionMode, setPermissionMode] = useLocalStorage('cockpit.permissionMode', 'default');
  const [sidebarWidth, setSidebarWidth] = useLocalStorage('cockpit.sidebarWidth', 290);
  const [sidebarCollapsed, setSidebarCollapsed] = useLocalStorage('cockpit.sidebarCollapsed', false);
  const [projectFilter, setProjectFilter] = useState('all');
  const [archived, setArchived] = useLocalStorage('cockpit.archived', []);
  const [autoCompact, setAutoCompact] = useLocalStorage('cockpit.autoCompact', true);

  const loadSessions = useCallback(
    () =>
      engine
        .listSessions()
        .then((s) => setSessions(Array.isArray(s) ? s : []))
        .catch(() => {}),
    []
  );

  const refreshSessions = useCallback(() => {
    setLoadingSessions(true);
    loadSessions().finally(() => setLoadingSessions(false));
  }, [loadSessions]);

  // Keep the sidebar current on its own, so a session started anywhere shows up
  // without a click. Cheap: Rust re-reads only the transcripts that changed. Not
  // while the pointer is over the sidebar: the list sorts by recency, and it must
  // not reorder under a click.
  useEffect(() => {
    const reload = () => {
      if (!document.querySelector('.sidebar:hover')) loadSessions();
    };
    const id = setInterval(reload, 30000);
    window.addEventListener('focus', reload);
    return () => {
      clearInterval(id);
      window.removeEventListener('focus', reload);
    };
  }, [loadSessions]);

  const fetchStats = useCallback(() => {
    setLoadingStats(true);
    Promise.allSettled([engine.usageLimits(), engine.usageStats()])
      .then(([l, s]) => {
        if (l.status === 'fulfilled') setLimits(l.value);
        if (s.status === 'fulfilled') setStats(s.value);
      })
      .finally(() => setLoadingStats(false));
  }, []);

  // Every live claude on the machine — polled continuously so the tile's badge
  // is right even while you're looking at a tab.
  const refreshLive = useCallback(() => {
    engine
      .liveSessions()
      .then((r) => setLive(Array.isArray(r) ? r : []))
      .catch(() => {})
      .finally(() => setLoadingLive(false));
  }, []);

  useEffect(() => {
    refreshLive();
    const id = setInterval(refreshLive, 4000);
    return () => clearInterval(id);
  }, [refreshLive]);

  // Tasks, polled like the board so the tab strip's PR badges stay current. Cheap:
  // Rust reads only what each transcript gained since the last call.
  const refreshTasks = useCallback(() => {
    engine
      .listTasks()
      .then((t) => setTasks(Array.isArray(t) ? t : []))
      .catch(() => {})
      .finally(() => setLoadingTasks(false));
  }, []);
  useEffect(() => {
    refreshTasks();
    const id = setInterval(refreshTasks, 10000);
    return () => clearInterval(id);
  }, [refreshTasks]);

  // Every PR and branch the tasks mention, once each. `key` changes only when
  // the set does, which is when GitHub needs asking about something new.
  const prRefs = useMemo(() => {
    const prs = new Map();
    const branches = new Map();
    for (const t of tasks) {
      for (const m of t.members) {
        for (const p of m.prs) prs.set(prKey(p), { repo: p.repo, number: p.number });
        if (m.branch) branches.set(branchKey(m.branch), m.branch);
      }
    }
    const key = [...prs.keys(), ...branches.keys()].sort().join(' ');
    return { prs: [...prs.values()], branches: [...branches.values()], key };
  }, [tasks]);
  const prRefsRef = useRef(prRefs);
  prRefsRef.current = prRefs;
  const refreshPrs = useCallback((force = false) => {
    const { prs, branches } = prRefsRef.current;
    if (!prs.length && !branches.length) return;
    engine
      .prStatus(prs, branches, force)
      .then((res) => {
        const byPr = {};
        for (const p of res.prs || []) byPr[prKey(p)] = p;
        const byBranch = {};
        for (const b of res.branches || []) byBranch[branchKey(b)] = b.pr || null;
        setPrInfo((cur) => ({
          prs: { ...cur.prs, ...byPr },
          branches: { ...cur.branches, ...byBranch },
          error: res.error || null,
        }));
      })
      .catch(() => {});
  }, []);
  // Rust caches GitHub's answers (90s for an open PR), so asking on every new
  // set and every 90s only reaches GitHub for what has gone stale.
  useEffect(() => {
    refreshPrs();
  }, [prRefs.key, refreshPrs]);
  useEffect(() => {
    const id = setInterval(refreshPrs, 90000);
    return () => clearInterval(id);
  }, [refreshPrs]);

  // Each session's place in its task, by session id. rank: its place in the
  // task's start order.
  const memberBySession = useMemo(() => {
    const out = new Map();
    for (const task of tasks) {
      task.members.forEach((member, rank) => out.set(member.sessionId, { task, member, rank }));
    }
    return out;
  }, [tasks]);
  const memberRef = useRef(memberBySession);
  memberRef.current = memberBySession;

  // A handed-over tab is named for its part of the task, and the part's name can
  // change after the tab first got one: its handover doc gets a heading, or the
  // session is renamed with /rename. A tab you renamed keeps your name, and so
  // does one the opening session named (`cockpit-tab --name`).
  useEffect(() => {
    setPanes((prev) => {
      let changed = false;
      const next = prev.map((p) => {
        if (p.titleEdited || p.launchName || !p.sessionId) return p;
        const hit = memberBySession.get(p.sessionId);
        const part = hit && hit.member.parentId ? hit.member.part : null;
        if (!part || part === p.title) return p;
        changed = true;
        return { ...p, title: part };
      });
      return changed ? next : prev;
    });
  }, [memberBySession]);

  // The work log for whichever day is being looked at. Cheap after the first
  // call: Rust caches what it derived per transcript and only re-reads the ones
  // that changed, so a refresh costs milliseconds.
  const refreshLog = useCallback(
    (date, force = false) => {
      const d = date || logDate;
      setLoadingLog(true);
      Promise.allSettled([engine.worklogDay(d), engine.worklogDays(180)])
        .then(([day, days]) => {
          if (days.status === 'fulfilled') setLogDays(Array.isArray(days.value) ? days.value : []);
          if (day.status !== 'fulfilled') return;
          // Show the derived day at once -- session titles, what landed -- then
          // let the model rewrite the lines into what actually happened. It is
          // one `claude -p` turn (~10s) and the answer is cached per day, so a
          // day you have already looked at comes back instantly.
          setLogDay(day.value);
          if (!day.value.entries.length) return;
          setWritingLog(true);
          engine
            .worklogSummarize(d, force)
            .then((withSummary) => {
              // Ignore a summary that landed after you moved to another day.
              setLogDay((cur) => (cur && cur.date === withSummary.date ? withSummary : cur));
            })
            .catch(() => {})
            .finally(() => setWritingLog(false));
        })
        .finally(() => setLoadingLog(false));
    },
    [logDate]
  );

  // Load the day whenever the selected day changes (including the first open).
  useEffect(() => {
    refreshLog(logDate);
  }, [logDate, refreshLog]);

  // Keep a live ref so the (once-registered) stream listener can call the latest.
  const refreshRef = useRef(refreshSessions);
  refreshRef.current = refreshSessions;

  // Live panes ref so the tab-naming interval reads current state without
  // re-subscribing on every stream update.
  const panesRef = useRef(panes);
  panesRef.current = panes;

  // Single global stream listener; route each message to its pane.
  useEffect(() => {
    const unlisten = listen('claude-stream', (e) => {
      const msg = e.payload;
      if (!msg || !msg.paneId) return;
      setPanes((prev) => prev.map((p) => (p.paneId === msg.paneId ? reducePane(p, msg) : p)));
      if (msg.kind === 'exit') setTimeout(() => refreshRef.current(), 400);
    });
    return () => {
      unlisten.then((f) => f()).catch(() => {});
    };
  }, []);

  // Requests from a running claude session (via `cockpit-tab`, which drops a
  // file in ~/.claude/cockpit/inbox). Today: "open me a new tab" — what the
  // handover skill needs so it can start the next session itself instead of
  // asking you to. Kept in a ref so the once-registered listener always calls
  // the current closure (model / folder state changes between requests).
  const onCommandRef = useRef(() => {});
  onCommandRef.current = (cmd) => {
    if (!cmd || cmd.action !== 'new-session') return;
    const cwd = cmd.cwd || (projectFilter !== 'all' ? projectFilter : lastCwd || home || '');
    const name = typeof cmd.name === 'string' && cmd.name.trim() ? cmd.name.trim() : null;
    startTerminalSession(cwd, cmd.command || null, name, cmd.newTask === true);
  };
  useEffect(() => {
    const unlisten = listen('cockpit-command', (e) => onCommandRef.current(e.payload));
    return () => {
      unlisten.then((f) => f()).catch(() => {});
    };
  }, []);

  // Rust's updater restarts an idle terminal tab onto a newly installed Claude
  // Code (updates.rs decides when that is safe). The tab resumes the session
  // its process was running, which differs from the id it started with after a
  // /clear or /resume inside it. A skill the tab was opened to run is not run
  // again.
  useEffect(() => {
    const unlisten = listen('cockpit-update-restart', (e) => {
      const { paneId, sessionId } = e.payload || {};
      if (!paneId || !sessionId) return;
      setPanes((prev) =>
        prev.map((p) =>
          p.paneId === paneId && p.mode === 'terminal'
            ? {
                ...p,
                sessionId,
                sessionStarted: true,
                pendingCommand: null,
                epoch: (p.epoch || 0) + 1,
              }
            : p
        )
      );
    });
    const unlistenBlocked = listen('cockpit-desktop-blocked', (e) =>
      setDesktopBlocked(!!e.payload?.blocked)
    );
    return () => {
      unlisten.then((f) => f()).catch(() => {});
      unlistenBlocked.then((f) => f()).catch(() => {});
    };
  }, []);

  // Which tabs wait for you. Rust pushes every change; the first read covers a
  // webview that loaded after the last push.
  useEffect(() => {
    const take = (s) => {
      if (s && s.marks) setAttention({ marks: s.marks, busy: s.busy || [] });
    };
    engine.attentionState().then(take).catch(() => {});
    const unlisten = listen('attention', (e) => take(e.payload));
    return () => {
      unlisten.then((f) => f()).catch(() => {});
    };
  }, []);

  // The questions list. Rust pushes every change; the first read covers a webview
  // that loaded after the last push.
  useEffect(() => {
    const take = (s) => {
      if (s && Array.isArray(s.questions)) setQuestions({ questions: s.questions, error: s.error || null });
    };
    engine.listQuestions().then(take).catch(() => {});
    const unlisten = listen('questions', (e) => take(e.payload));
    return () => {
      unlisten.then((f) => f()).catch(() => {});
    };
  }, []);

  // An answer for a question asked from a chat tab: it joins that tab's message
  // queue, which waits for the turn to end and never touches the composer.
  const sendRef = useRef(null);
  sendRef.current = send;
  useEffect(() => {
    const unlisten = listen('question-chat', (e) => {
      const { paneId, line } = e.payload || {};
      if (paneId && line) sendRef.current(paneId, line);
    });
    return () => {
      unlisten.then((f) => f()).catch(() => {});
    };
  }, []);

  // Open external links in the real browser instead of letting them navigate
  // (and hijack) the app's own webview. Capture phase so we intercept every
  // anchor — chat markdown links (Confluence, Jira, …) included — before the
  // webview follows the href.
  useEffect(() => {
    const onClick = (e) => {
      const a = e.target.closest?.('a[href]');
      if (!a) return;
      const href = a.getAttribute('href') || '';
      // Route any http(s) link to the system browser (covers normal, cmd/ctrl,
      // and middle clicks — we never want one navigating the app's webview).
      if (/^https?:\/\//i.test(href)) {
        e.preventDefault();
        engine.openExternal(href).catch(() => {});
      }
    };
    document.addEventListener('click', onClick, true);
    document.addEventListener('auxclick', onClick, true); // middle-click
    return () => {
      document.removeEventListener('click', onClick, true);
      document.removeEventListener('auxclick', onClick, true);
    };
  }, []);

  // Queue driver: when a chat pane is idle with queued messages, start the next.
  useEffect(() => {
    const p = panes.find(
      (x) => x.mode !== 'terminal' && !x.running && x.queue && x.queue.length > 0
    );
    if (!p) return;
    const [next, ...rest] = p.queue;
    setPanes((prev) =>
      prev.map((x) =>
        x.paneId === p.paneId
          ? {
              ...x,
              queue: rest,
              running: true,
              error: null,
              gotResult: false,
              stderr: [],
              title:
                next === '/compact'
                  ? x.title
                  : !x.title || x.title === 'New session'
                    ? deriveTitle(next)
                    : x.title,
              blocks: [
                ...x.blocks,
                next === '/compact'
                  ? {
                      id: `c${Date.now()}`,
                      type: 'system',
                      text: '⟳ Auto-compacting context to reduce usage…',
                      level: 'info',
                    }
                  : { id: `u${Date.now()}`, type: 'user-text', text: next },
              ],
            }
          : x
      )
    );
    setLastCwd(p.cwd);
    engine
      .startMessage({
        paneId: p.paneId,
        cwd: p.cwd,
        prompt: next,
        sessionId: p.sessionId || null,
        model: p.model || null,
        permissionMode: p.permissionMode || 'default',
      })
      .catch((err) => updatePane(p.paneId, { running: false, error: String(err) }));
    setTimeout(() => refreshRef.current(), 1500);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [panes]);

  // Auto-compaction: headless `claude -p` (unlike the interactive terminal)
  // never compacts, so context ramps to the model ceiling and every turn
  // re-pays for it. When an idle chat pane crosses the threshold, inject
  // `/compact` (confirmed honored over the stream-json stdin) to reset it.
  useEffect(() => {
    if (!autoCompact) return;
    const p = panes.find(
      (x) =>
        x.mode !== 'terminal' &&
        !x.running &&
        !x.compacting &&
        !x.compactRequested &&
        (x.contextTokens || 0) >= autoCompactThreshold(x.contextWindow) &&
        (x.queue || [])[0] !== '/compact'
    );
    if (!p) return;
    setPanes((prev) =>
      prev.map((x) =>
        x.paneId === p.paneId
          ? { ...x, compactRequested: true, queue: ['/compact', ...(x.queue || [])] }
          : x
      )
    );
  }, [panes, autoCompact]);

  // ─── Tabs survive a restart ───────────────────────────────────────────────
  // Quitting kills every pane's claude process, but not its session: the
  // transcript is on disk and the id is enough to bring it back (`--resume`,
  // which TerminalView passes whenever a pane already knows its id). So the tab
  // STRIP is persisted — ids, folders, titles, modes — and rebuilt on launch.
  // Never the transcripts: chat blocks are re-read from disk on demand, and
  // running/queue state belongs to a process that no longer exists.
  const PANES_KEY = 'cockpit.panes';
  const slimPane = (p) => ({
    paneId: p.paneId,
    sessionId: p.sessionId,
    cwd: p.cwd,
    title: p.title,
    titleEdited: p.titleEdited,
    autoName: p.autoName,
    handoverFrom: p.handoverFrom,
    launchName: p.launchName,
    launchNewTask: p.launchNewTask,
    filePath: p.filePath,
    mode: p.mode,
    model: p.model,
    permissionMode: p.permissionMode,
  });

  // First-run init: resolve home, load session index, restore the tab strip.
  const didInit = useRef(false);
  const restored = useRef(false);
  useEffect(() => {
    if (didInit.current) return;
    didInit.current = true;
    try {
      const saved = JSON.parse(window.localStorage.getItem(PANES_KEY) || '{}');
      const list = Array.isArray(saved.panes) ? saved.panes : [];
      if (list.length) {
        // needsLoad: a restored chat pane reads its transcript back the first
        // time you look at it, so launch doesn't parse every open session.
        const back = list.map((x) => ({
          ...newPane(x),
          paneId: x.paneId,
          titleEdited: !!x.titleEdited,
          handoverFrom: x.handoverFrom || null,
          sessionStarted: !!x.sessionId,
          needsLoad: x.mode !== 'terminal' && !!x.filePath,
        }));
        setPanes(back);
        setActivePaneId(
          back.some((x) => x.paneId === saved.activePaneId) ? saved.activePaneId : null
        );
      }
    } catch {
      /* nothing saved, or unreadable — start clean */
    }
    restored.current = true;
    (async () => {
      let h = '';
      try {
        h = await engine.homeDir();
      } catch {
        /* ignore */
      }
      setHome(h);
      refreshSessions();
      fetchStats();
    })();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Persist the strip on every change — the app can be quit or killed without
  // warning, so there is no "on quit" moment to rely on.
  useEffect(() => {
    if (!restored.current) return; // don't clobber the save before it's read
    try {
      window.localStorage.setItem(
        PANES_KEY,
        JSON.stringify({ panes: panes.map(slimPane), activePaneId })
      );
    } catch {
      /* quota — the tabs just won't come back */
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [panes, activePaneId]);

  // A restored chat pane loads its transcript when you first open it.
  useEffect(() => {
    const p = panes.find((x) => x.paneId === activePaneId && x.needsLoad);
    if (!p) return;
    updatePane(p.paneId, { needsLoad: false });
    engine
      .readSession(p.filePath)
      .then((entries) => {
        const t = transcriptToBlocks(entries);
        setPanes((prev) =>
          prev.map((x) =>
            x.paneId === p.paneId
              ? { ...x, blocks: t.blocks, toolNames: t.toolNames, cwd: t.cwd || x.cwd }
              : x
          )
        );
      })
      .catch((err) => updatePane(p.paneId, { error: String(err) }));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activePaneId, panes]);

  // Tell the updater which tab is on screen.
  useEffect(() => {
    engine.setActivePane(activePaneId).catch(() => {});
  }, [activePaneId]);

  const activePane = panes.find((p) => p.paneId === activePaneId) || null;
  // Open questions by the tab their answer goes to, for the tab strip's badges.
  const asks = useMemo(() => asksByPane(questions.questions), [questions]);
  const questionsCount = questions.questions.filter(wantsYou).length;

  function openQuestions(n = null) {
    setHomeView('questions');
    setActivePaneId(null);
    setQuestionFocus(n == null ? null : { n, at: Date.now() });
  }
  const modelOptions = useMemo(() => buildModelOptions(stats), [stats]);
  // A running session's registry name (its file goes when it exits), for the
  // sidebar's search.
  const liveNames = useMemo(() => new Map(live.map((r) => [r.sessionId, r.name])), [live]);
  // Each tab's tooltip, a badge with the PR its session is on, and its task:
  // tabs of one task share a tab in the strip (SessionTabs.jsx).
  const tabInfo = useMemo(() => {
    const out = {};
    for (const p of panes) {
      const hit = p.sessionId ? memberBySession.get(p.sessionId) : null;
      const lines = [p.title];
      let badge = null;
      let inTask = null;
      if (hit) {
        inTask = { id: hit.task.id, title: hit.task.title, rank: hit.rank };
      } else if (p.handoverFrom && p.handoverFrom.sessionId && !p.launchNewTask) {
        // Handed over to seconds ago: the board learns of it on a later read, so
        // until then it joins the task of the session that handed over to it.
        // Not when that session started a new task with it (`--new-task`).
        const from = memberBySession.get(p.handoverFrom.sessionId);
        if (from) inTask = { id: from.task.id, title: from.task.title, rank: Infinity };
      }
      if (hit) {
        const { task, member } = hit;
        if (task.members.length > 1) lines.push(`Task: ${task.title}`);
        const w = workOf(member, prInfo);
        if (w.pr) {
          const st = prStateOf(w.pr.info);
          const name = `${shortRepo(w.pr.repo)} #${w.pr.number}`;
          const prTitle = w.pr.info && w.pr.info.title ? `: ${w.pr.info.title}` : '';
          lines.push(`PR: ${name} (${st.text})${prTitle}`);
          badge = {
            text: `#${w.pr.number}`,
            cls: st.cls,
            url: w.pr.url || (w.pr.info && w.pr.info.url),
            title: `${name}, ${st.text}. Click to open it on GitHub.`,
          };
        } else if (w.branch) {
          lines.push(`Branch: ${w.branch.branch} (no PR yet)`);
        }
        if (!w.pr && w.watched.length) {
          const names = w.watched.map((x) => `${shortRepo(x.repo)} #${x.number}`);
          lines.push(`Watching: ${names.join(', ')}`);
        }
      }
      if (p.handoverFrom) lines.push(`Handed over from ${p.handoverFrom.name}`);
      out[p.paneId] = { tooltip: lines.join('\n'), badge, task: inTask };
    }
    return out;
  }, [panes, memberBySession, prInfo]);

  const updatePane = useCallback((paneId, patch) => {
    setPanes((prev) => prev.map((p) => (p.paneId === paneId ? { ...p, ...patch } : p)));
  }, []);

  // Load the skill launcher's list; re-load per active folder so project-scoped
  // skills for the current pane show up too.
  useEffect(() => {
    engine
      .listSkills(activePane?.cwd)
      .then((s) => setSkills(Array.isArray(s) ? s : []))
      .catch(() => {});
  }, [activePane?.cwd]);

  // Auto-name terminal tabs from their own session. Each fresh terminal pins its
  // session id at spawn (`--session-id`), so we read that exact transcript's
  // title — no folder-scanning, no collisions with the user's other concurrent
  // sessions. (Chat tabs already derive a title from their first message.)
  useEffect(() => {
    const tick = async () => {
      for (const p of panesRef.current) {
        if (p.mode !== 'terminal' || !p.autoName || p.titleEdited) continue;
        // 1. Discover the session id claude generated for this fresh terminal
        //    (from its registry file). Until claude registers it, there's nothing
        //    to name from — the tab stays "New session".
        if (!p.sessionId) {
          try {
            const sid = await engine.ptySessionId(p.paneId);
            if (sid) {
              // The name the opening session gave this tab is the part's name on
              // the Tasks board too.
              if (p.launchName) engine.setPartName(sid, p.launchName).catch(() => {});
              // `cockpit-tab --new-task`: the work handed over is a task of its own.
              if (p.launchNewTask) engine.setTaskRoot(sid, true).catch(() => {});
              setPanes((prev) =>
                prev.map((x) =>
                  x.paneId === p.paneId && !x.sessionId
                    ? { ...x, sessionId: sid, sessionStarted: true }
                    : x
                )
              );
            }
          } catch {
            /* ignore */
          }
          continue; // name it on a later tick, once the id (and transcript) exist
        }
        // 2. Was this session handed over to by another session? If so the tab
        //    is named for its part of the task: the name the opening session gave
        //    it, else the part the Tasks board derived. Until the board knows the
        //    session, it is named after the tab that sent it ("HO1: <its title>").
        //    It is not named from its transcript's own title, which comes from a
        //    command artifact.
        if (!p.handoverFrom) {
          try {
            const ho = await engine.sessionHandover(p.sessionId);
            if (ho) {
              // Prefer the live tab's own title (it reflects a rename the user
              // made); fall back to the sending session's transcript title.
              const live = panesRef.current.find(
                (x) => x.sessionId && x.sessionId === ho.fromSessionId
              );
              const liveTitle = live && live.title !== 'New session' ? live.title : null;
              const from = liveTitle || ho.fromTitle;
              // Named for its own part of the task, not for the tab it came from:
              // several tabs handed over by one session would all read the same.
              const hit = memberRef.current.get(p.sessionId);
              const part = hit && hit.member.parentId ? hit.member.part : null;
              const title = p.launchName || part || handoverTitle(from);
              if (title) {
                setPanes((prev) =>
                  prev.map((x) =>
                    x.paneId === p.paneId && !x.titleEdited
                      ? {
                          ...x,
                          title,
                          handoverFrom: {
                            sessionId: ho.fromSessionId || null,
                            name: ho.fromName,
                            title: from,
                          },
                        }
                      : x
                  )
                );
                continue; // handed-over tabs keep the handover name
              }
            }
          } catch {
            /* ignore */
          }
        } else {
          continue; // already named from its handover
        }
        // 3. Name the tab from that session's transcript (aiTitle/summary/prompt).
        try {
          const title = await engine.sessionTitle(p.sessionId);
          if (!title) continue;
          const me = panesRef.current.find((x) => x.paneId === p.paneId);
          if (!me || me.titleEdited || me.title === title) continue;
          setPanes((prev) =>
            prev.map((x) => (x.paneId === p.paneId && !x.titleEdited ? { ...x, title } : x))
          );
        } catch {
          /* ignore */
        }
      }
    };
    const id = setInterval(tick, 3000);
    return () => clearInterval(id);
  }, []);

  function startTerminalSession(cwd, pendingCommand = null, name = null, newTask = false) {
    const p = newPane({
      cwd,
      model,
      permissionMode,
      mode: 'terminal',
      pendingCommand, // typed into the new terminal once claude is ready
      autoName: true, // id + title are discovered once claude registers the session
      title: name || 'New session',
      launchName: name || null,
      launchNewTask: newTask || null,
    });
    setPanes((prev) => [...prev, p]);
    setActivePaneId(p.paneId);
    return p;
  }

  function openNewSession() {
    startTerminalSession(projectFilter !== 'all' ? projectFilter : lastCwd || home || '');
  }

  // Start a session in ANY folder — including one with no existing sessions —
  // via the native folder picker. Lands the transcript in the chosen folder so
  // it's resumable from there (both `claude --resume` and the sidebar).
  async function openNewSessionInFolder() {
    let dir;
    try {
      dir = await engine.pickFolder(
        projectFilter !== 'all' ? projectFilter : lastCwd || home || undefined
      );
    } catch {
      return; // picker error
    }
    if (!dir) return; // cancelled
    setLastCwd(dir);
    startTerminalSession(dir);
  }

  // Run a skill / slash command as if you'd typed it into the active pane. A
  // terminal pane gets it injected into its PTY; a chat pane queues it; from the
  // dashboard we open a fresh terminal and inject once it's ready.
  function runSkill(skill, args) {
    const argStr = (args || '').trim();
    const cmd = '/' + skill.name + (argStr ? ' ' + argStr : '');
    if (!activePane) {
      const cwd = projectFilter !== 'all' ? projectFilter : lastCwd || home || '';
      const p = newPane({
        cwd,
        model,
        permissionMode,
        mode: 'terminal',
        pendingCommand: cmd,
        autoName: true,
      });
      setPanes((prev) => [...prev, p]);
      setActivePaneId(p.paneId);
      return;
    }
    if (activePane.mode === 'terminal') {
      engine.ptyRunCommand(activePane.paneId, cmd).catch(() => {});
    } else {
      send(activePane.paneId, cmd);
    }
  }

  function onRunSkill(skill) {
    if (skill.takesArgs) setPendingSkill(skill);
    else runSkill(skill, '');
  }

  async function openHistorical(meta) {
    const existing = panes.find((p) => p.sessionId === meta.sessionId);
    if (existing) {
      setActivePaneId(existing.paneId);
      return;
    }
    const p = newPane({
      cwd: meta.cwd,
      model,
      permissionMode,
      sessionId: meta.sessionId,
      title: meta.title,
      filePath: meta.filePath,
    });
    setPanes((prev) => [...prev, p]);
    setActivePaneId(p.paneId);
    try {
      const entries = await engine.readSession(meta.filePath);
      const t = transcriptToBlocks(entries);
      setPanes((prev) =>
        prev.map((x) =>
          x.paneId === p.paneId
            ? {
                ...x,
                blocks: t.blocks,
                toolNames: t.toolNames,
                sessionId: t.sessionId || x.sessionId,
                cwd: t.cwd || x.cwd,
              }
            : x
        )
      );
    } catch (err) {
      updatePane(p.paneId, { error: String(err) });
    }
  }

  function toggleMode(p) {
    const next = p.mode === 'terminal' ? 'chat' : 'terminal';
    if (next === 'terminal') engine.stopMessage(p.paneId).catch(() => {}); // free the chat process
    updatePane(p.paneId, { mode: next, running: false });
  }

  async function pickFolderForPane(p) {
    try {
      const dir = await engine.pickFolder(p.cwd || home);
      if (dir) {
        updatePane(p.paneId, { cwd: dir, epoch: (p.epoch || 0) + 1 });
        setLastCwd(dir);
      }
    } catch {
      /* cancelled */
    }
  }

  // `next`: the tab to show if this one is on screen (the task's list passes the
  // next session in the task); else the last tab.
  function closePane(paneId, next = null) {
    engine.stopMessage(paneId).catch(() => {}); // end the persistent chat process if any
    engine.forgetPane(paneId).catch(() => {}); // and its "ready" mark
    setPanes((prev) => prev.filter((x) => x.paneId !== paneId));
    setActivePaneId((cur) => {
      if (cur !== paneId) return cur;
      const remaining = panes.filter((x) => x.paneId !== paneId);
      if (next && remaining.some((x) => x.paneId === next)) return next;
      return remaining.length ? remaining[remaining.length - 1].paneId : null;
    });
  }

  function archiveSession(sessionId) {
    if (!sessionId) return;
    setArchived((prev) => (prev.includes(sessionId) ? prev : [...prev, sessionId]));
  }

  function unarchiveSession(sessionId) {
    setArchived((prev) => prev.filter((id) => id !== sessionId));
  }

  async function deleteSession(meta) {
    const ok = await engine.confirmDialog(
      `Permanently delete this session?\n\n"${meta.title || meta.sessionId}"`,
      { title: 'Delete session', kind: 'warning' }
    );
    if (!ok) return;
    try {
      await engine.deleteSession(meta.filePath);
    } catch {
      /* ignore */
    }
    setArchived((prev) => prev.filter((id) => id !== meta.sessionId));
    setPanes((prev) => prev.filter((p) => p.sessionId !== meta.sessionId));
    refreshSessions();
  }

  // Enqueue a message; the driver effect below starts it when the pane is idle.
  function send(paneId, prompt) {
    const text = prompt.trim();
    if (!text) return;
    setPanes((prev) =>
      prev.map((p) => (p.paneId === paneId ? { ...p, queue: [...(p.queue || []), text] } : p))
    );
  }

  function stop(paneId) {
    updatePane(paneId, { queue: [] }); // also drop anything queued
    const pane = panes.find((p) => p.paneId === paneId);
    if (pane && pane.running) engine.stopMessage(paneId).catch(() => {});
  }

  function editQueued(paneId, index, text) {
    const t = text.trim();
    setPanes((prev) =>
      prev.map((p) => {
        if (p.paneId !== paneId) return p;
        const q = p.queue || [];
        const queue = t ? q.map((m, i) => (i === index ? t : m)) : q.filter((_, i) => i !== index);
        return { ...p, queue };
      })
    );
  }

  function removeQueued(paneId, index) {
    setPanes((prev) =>
      prev.map((p) =>
        p.paneId === paneId ? { ...p, queue: (p.queue || []).filter((_, i) => i !== index) } : p
      )
    );
  }

  function patchPane(paneId, patch) {
    updatePane(paneId, patch);
    // mirror per-session prefs to globals so new sessions inherit them
    if ('model' in patch) setModel(patch.model);
    if ('permissionMode' in patch) setPermissionMode(patch.permissionMode);
  }

  async function pickFolderForActive() {
    if (!activePane) return;
    try {
      const dir = await engine.pickFolder(activePane.cwd || home);
      if (dir) {
        updatePane(activePane.paneId, { cwd: dir });
        setLastCwd(dir);
      }
    } catch {
      /* user cancelled */
    }
  }

  return (
    <div className="app">
      <TitleBar
        activePaneId={activePaneId}
        onHome={() => {
          setHomeView('usage');
          setActivePaneId(null);
        }}
        homeView={homeView}
        onBoard={() => {
          setHomeView('sessions');
          setActivePaneId(null);
          refreshLive();
        }}
        boardCount={live.length}
        onLog={() => {
          setHomeView('worklog');
          setActivePaneId(null);
          // Jump back to today whenever the tab is clicked: "what did I work on
          // today" is the question, and a day left selected from last time isn't
          // the answer.
          const t = localToday();
          if (t !== logDate) setLogDate(t);
          else refreshLog(t);
        }}
        logCount={logDay && logDay.date === localToday() ? logDay.entries.length : 0}
        onTasks={() => {
          setHomeView('tasks');
          setActivePaneId(null);
          refreshTasks();
          refreshPrs();
        }}
        tasksCount={tasks.filter((t) => t.live > 0 && t.members.length > 1).length}
        onQuestions={() => openQuestions()}
        questionsCount={questionsCount}
        skills={skills}
        onRunSkill={onRunSkill}
        // Where a skill picked from the menu runs: see runSkill.
        skillTarget={
          activePane
            ? `"${activePane.title}"`
            : `a new session in ${projectName(
                projectFilter !== 'all' ? projectFilter : lastCwd || home || ''
              )}`
        }
      />
      <SessionTabs
        panes={panes}
        activePaneId={activePaneId}
        onSelect={setActivePaneId}
        onClose={closePane}
        onNew={openNewSession}
        onReorder={(ids) =>
          // The tabs in the order a drag left them (a task's tab moves all of its
          // tabs). A tab opened during the drag goes last. The strip is saved on
          // every change, so the order survives a restart.
          setPanes((prev) => {
            const at = new Map(ids.map((id, i) => [id, i]));
            const place = (p) => (at.has(p.paneId) ? at.get(p.paneId) : ids.length);
            const next = [...prev].sort((a, b) => place(a) - place(b));
            return next.every((p, i) => p === prev[i]) ? prev : next;
          })
        }
        onRename={(id, title) => {
          updatePane(id, { title, titleEdited: true });
          // The same name for its part on the Tasks board.
          const p = panes.find((x) => x.paneId === id);
          if (p && p.sessionId) {
            engine.setPartName(p.sessionId, title).then(refreshTasks).catch(() => {});
          }
        }}
        tabInfo={tabInfo}
        marks={attention.marks}
        busy={attention.busy}
        asks={asks}
        onOpenQuestion={openQuestions}
        onOpenUrl={(url) => engine.openExternal(url).catch(() => {})}
      />
      {desktopBlocked && (
        <div className="blocked-banner" role="alert">
          <span>
            macOS is blocking Cockpit from your Desktop folder, so tabs working there fail with
            EPERM. Relaunching Cockpit clears it, and your tabs reopen where they were. If it
            comes back, allow Cockpit in System Settings, Privacy &amp; Security, Files and
            Folders.
          </span>
          <button className="blocked-banner-btn" onClick={() => engine.relaunchApp().catch(() => {})}>
            Relaunch
          </button>
        </div>
      )}
      <div className="app-body">
        <Sidebar
          width={sidebarWidth}
          onResize={setSidebarWidth}
          collapsed={sidebarCollapsed}
          onToggleCollapse={() => setSidebarCollapsed((v) => !v)}
          sessions={sessions}
          loading={loadingSessions}
          onRefresh={refreshSessions}
          onOpen={openHistorical}
          activeSessionId={activePane?.sessionId}
          names={liveNames}
          home={home}
          project={projectFilter}
          onProjectChange={setProjectFilter}
          onNewSession={openNewSession}
          onBrowseFolder={openNewSessionInFolder}
          archived={archived}
          onArchive={archiveSession}
          onUnarchive={unarchiveSession}
          onDelete={deleteSession}
        />
        <main className="main">
          {/* terminal-mode panes stay mounted so their PTY survives tab switches.
              They are placed by pane id, not tab order, so dragging a tab to a
              new place moves no terminal in the page: a moved terminal loses
              keyboard focus. */}
          {panes
            .filter((p) => p.mode === 'terminal')
            .sort((a, b) => (a.paneId < b.paneId ? -1 : a.paneId > b.paneId ? 1 : 0))
            .map((p) => (
              <div
                key={p.paneId}
                className="pane-host"
                style={{ display: p.paneId === activePaneId ? 'flex' : 'none' }}
              >
                <TerminalSession
                  pane={p}
                  active={p.paneId === activePaneId}
                  home={home}
                  onPickFolder={() => pickFolderForPane(p)}
                  onRestart={() =>
                    // pendingCommand: a skill the tab was opened to run runs once,
                    // not again on every restart.
                    updatePane(p.paneId, { epoch: (p.epoch || 0) + 1, pendingCommand: null })
                  }
                  onToggleMode={() => toggleMode(p)}
                />
              </div>
            ))}
          {/* chat-mode active pane (chat transcript lives in App state) */}
          {activePane && activePane.mode !== 'terminal' && (
            <div className="pane-host" style={{ display: 'flex' }}>
              <SessionView
                key={activePane.paneId}
                pane={activePane}
                home={home}
                models={modelOptions}
                onSend={(text) => send(activePane.paneId, text)}
                onStop={() => stop(activePane.paneId)}
                onEditQueued={(i, t) => editQueued(activePane.paneId, i, t)}
                onRemoveQueued={(i) => removeQueued(activePane.paneId, i)}
                onPatch={(patch) => patchPane(activePane.paneId, patch)}
                onPickFolder={() => pickFolderForPane(activePane)}
                onToggleMode={() => toggleMode(activePane)}
                autoCompact={autoCompact}
                onToggleAutoCompact={() => setAutoCompact(!autoCompact)}
              />
            </div>
          )}
          {activePaneId === null && homeView === 'sessions' && (
            <SessionsBoard
              rows={live}
              loading={loadingLive}
              onRefresh={refreshLive}
              panes={panes}
              onOpen={(s) =>
                s.paneId
                  ? setActivePaneId(s.paneId)
                  : openHistorical({
                      sessionId: s.sessionId,
                      cwd: s.cwd,
                      title: s.title || s.name,
                      filePath: s.filePath,
                    })
              }
              onNew={openNewSession}
              home={home}
            />
          )}
          {activePaneId === null && homeView === 'tasks' && (
            <TasksBoard
              tasks={tasks}
              prInfo={prInfo}
              loading={loadingTasks}
              home={home}
              onRefresh={() => {
                refreshTasks();
                refreshPrs(true);
              }}
              onOpen={(m) =>
                m.paneId
                  ? setActivePaneId(m.paneId)
                  : openHistorical({
                      sessionId: m.sessionId,
                      cwd: m.cwd,
                      title: m.part,
                      filePath: m.filePath,
                    })
              }
              onOpenUrl={(url) => engine.openExternal(url).catch(() => {})}
              onOpenDoc={(path) => engine.openHandoverDoc(path).catch(() => {})}
              onRenameTask={(id, title) =>
                engine.setTaskTitle(id, title).then(refreshTasks).catch(() => {})
              }
              onSetTaskRoot={(sessionId, root) =>
                engine.setTaskRoot(sessionId, root).then(refreshTasks).catch(() => {})
              }
            />
          )}
          {activePaneId === null && homeView === 'questions' && (
            <QuestionsBoard
              questions={questions.questions}
              error={questions.error}
              panes={panes}
              focus={questionFocus}
              onAnswer={(n, text) => engine.answerQuestion(n, text)}
              onCancel={(n) => engine.cancelAnswer(n)}
              onDismiss={(n) => engine.dismissQuestion(n)}
              onGoToTab={(paneId) => setActivePaneId(paneId)}
              onRefresh={() =>
                engine
                  .listQuestions()
                  .then((s) => setQuestions({ questions: s.questions || [], error: s.error || null }))
                  .catch(() => {})
              }
            />
          )}
          {activePaneId === null && homeView === 'worklog' && (
            <Worklog
              day={logDay}
              days={logDays}
              date={logDate}
              today={localToday()}
              loading={loadingLog}
              writing={writingLog}
              onPickDate={setLogDate}
              onRefresh={() => refreshLog(logDate, true)}
              onAddNote={async (text, detail) => {
                await engine.worklogAdd({
                  text,
                  detail,
                  cwd: activePane?.cwd || (projectFilter !== 'all' ? projectFilter : lastCwd || ''),
                });
                // A note always lands on today, so show today if we're not there.
                const t = localToday();
                if (t !== logDate) setLogDate(t);
                else refreshLog(t);
              }}
              onDeleteNote={async (entry) => {
                await engine.worklogDelete(logDate, entry.id).catch(() => {});
                refreshLog(logDate);
              }}
              onOpenSession={(e) =>
                openHistorical({
                  sessionId: e.sessionId,
                  cwd: e.cwd,
                  title: e.headline,
                  filePath: e.filePath,
                })
              }
              panes={panes}
              home={home}
            />
          )}
          {activePaneId === null &&
            homeView !== 'sessions' &&
            homeView !== 'worklog' &&
            homeView !== 'tasks' &&
            homeView !== 'questions' && (
            <Dashboard
              limits={limits}
              stats={stats}
              loading={loadingStats}
              onRefresh={fetchStats}
              onNew={openNewSession}
              home={home}
            />
          )}
        </main>
      </div>
      {pendingSkill && (
        <SkillArgsDialog
          skill={pendingSkill}
          onRun={(args) => {
            runSkill(pendingSkill, args);
            setPendingSkill(null);
          }}
          onCancel={() => setPendingSkill(null)}
        />
      )}
    </div>
  );
}
