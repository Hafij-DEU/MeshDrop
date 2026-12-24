import { StrictMode, useEffect, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { App } from './App.tsx';
import { ClipboardPicker } from './components/ClipboardPicker.tsx';
import { lang, loadLang, onLangChange } from './i18n.ts';
import './styles.css';
import './pages.css';
import { hasThemedTitleBar } from './theme.ts';

/** Remounts the app in the new language when it changes in Settings. */
function Root() {
  const [l, setL] = useState(lang);
  useEffect(() => onLangChange(() => setL(lang())), []);
  if (location.hash === '#picker') return <ClipboardPicker key={l} />;
  return (
    <>
      {hasThemedTitleBar && <header className="meshdrop-titlebar">Reefora Drop</header>}
      <App key={l} />
    </>
  );
}

void loadLang().then(() =>
  createRoot(document.getElementById('root')!).render(
    <StrictMode>
      <Root />
    </StrictMode>,
  ),
);
