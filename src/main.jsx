import React from 'react';
import ReactDOM from 'react-dom/client';
import App from './App';
import './styles/app.css';

// NOTE: intentionally NOT wrapped in <React.StrictMode>. Strict mode double-mounts
// effects in dev, which would briefly register two `claude-stream` listeners and
// double-apply streamed events (duplicated text). Production builds don't do this.
ReactDOM.createRoot(document.getElementById('root')).render(<App />);
