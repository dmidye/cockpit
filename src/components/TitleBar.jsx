import PageIcon from './PageIcon';
import SkillsMenu from './SkillsMenu';

// Draggable macOS title bar: the traffic-light inset, the page tabs (Usage,
// Sessions, Tasks, Work log, Questions) and, at the right, the skills dropdown.
// The session tabs have their own row below it (`SessionTabs`).
export default function TitleBar({
  activePaneId,
  onHome,
  homeView,
  onBoard,
  boardCount,
  onLog,
  logCount,
  onTasks,
  tasksCount,
  onQuestions,
  questionsCount,
  skills,
  skillTarget,
  onRunSkill,
}) {
  return (
    <div className="titlebar" data-tauri-drag-region>
      <div className="traffic-spacer" />
      {/* The pages, each labelled and in its own color: the first four looked
          alike as bare glyphs. */}
      <nav className="page-tabs">
        {[
          {
            id: 'usage',
            label: 'Usage',
            onClick: onHome,
            title: 'Usage · your Claude plan limits and reasoning effort',
          },
          {
            id: 'sessions',
            label: 'Sessions',
            onClick: onBoard,
            count: boardCount,
            title: 'Sessions · what every live Claude session is working on',
          },
          {
            id: 'tasks',
            label: 'Tasks',
            onClick: onTasks,
            count: tasksCount,
            title: 'Tasks · which sessions belong to which piece of work, and the PR each one is on',
          },
          {
            id: 'worklog',
            label: 'Work log',
            onClick: onLog,
            count: logCount,
            title: 'Work log · what you worked on today',
          },
          {
            id: 'questions',
            label: 'Questions',
            onClick: onQuestions,
            count: questionsCount,
            title: 'Questions · what sessions are waiting for you to decide, by number',
          },
        ].map((pg) => (
          <button
            key={pg.id}
            className={
              'page-tab ' + pg.id + (activePaneId === null && homeView === pg.id ? ' active' : '')
            }
            onClick={pg.onClick}
            title={pg.title}
          >
            <span className="page-tab-icon">
              <PageIcon name={pg.id} />
            </span>
            <span className="page-tab-label">{pg.label}</span>
            {pg.count > 0 && <span className="page-tab-count">{pg.count}</span>}
          </button>
        ))}
      </nav>
      <div className="titlebar-right">
        <SkillsMenu skills={skills} target={skillTarget} onRun={onRunSkill} />
      </div>
    </div>
  );
}
