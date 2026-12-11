// The icon for each home page. Its tab in the title bar and its own header both
// use it, so a page looks like the tab that opens it. Drawn in currentColor: the
// tab and the header give each page its color.
const SHAPES = {
  // A terminal window: the live claude sessions.
  sessions: (
    <>
      <rect x="1.75" y="2.75" width="12.5" height="10.5" rx="2" />
      <path d="M4.75 6.4l2 1.6-2 1.6M8.25 10h3" />
    </>
  ),
  // A branch: sessions handed over one to the next, and their PRs.
  tasks: (
    <>
      <circle cx="4.5" cy="3.5" r="1.6" />
      <circle cx="4.5" cy="12.5" r="1.6" />
      <circle cx="11.5" cy="6.5" r="1.6" />
      <path d="M4.5 5.1v5.8M11.5 8.1c0 2.2-2.4 2.6-5.4 3.4" />
    </>
  ),
  // A speech bubble with a question mark: what sessions are waiting for you to decide.
  questions: (
    <>
      <path d="M3.25 2.75h9.5a1.5 1.5 0 0 1 1.5 1.5v6a1.5 1.5 0 0 1-1.5 1.5H8l-3 2.5v-2.5H3.25a1.5 1.5 0 0 1-1.5-1.5v-6a1.5 1.5 0 0 1 1.5-1.5z" />
      <path d="M6.5 5.9a1.55 1.55 0 0 1 3 .45c0 1-1.5 1.15-1.5 2.05" />
      <path d="M8 10.1v.05" />
    </>
  ),
  // A page of lines: the day's record.
  worklog: (
    <>
      <rect x="2.75" y="1.75" width="10.5" height="12.5" rx="1.75" />
      <path d="M5.5 5.25h5M5.5 8h5M5.5 10.75h3" />
    </>
  ),
};

export default function PageIcon({ name, size = 16 }) {
  if (name === 'usage') {
    return <img className="page-icon-logo" src="/logo.png" alt="" width={size} height={size} />;
  }
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      {SHAPES[name]}
    </svg>
  );
}
