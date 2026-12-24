// Settings as a window over the page it was opened from (PC and tablet): the sections and a search box
// on the left, the picked section on the right. On a phone the sections stay pages (App.tsx).
import { useEffect, useRef, type ReactNode } from 'react';
import { mark, t } from '../i18n.ts';
import { PAGE, PAGES, type PageId } from '../registry.ts';
import { Glyph, PageIcon } from './Kit.tsx';
import { PageChanges, PageStamp } from './ReleaseNotes.tsx';
import { Search } from './Search.tsx';

/** The sections, in order; About is the last one. */
export const SETTINGS_IDS: readonly PageId[] = PAGES.filter((p) => p.group === 'settings' || p.id === 'About').map((p) => p.id);

export function SettingsWindow({ page, onPick, onClose, dot, children }: {
  page: PageId;
  onPick: (page: PageId, key?: string) => void;
  onClose: () => void;
  dot: (page: PageId) => ReactNode;
  children: ReactNode;
}) {
  const box = useRef<HTMLDivElement>(null);
  const body = useRef<HTMLDivElement>(null);
  const close = useRef(onClose);
  close.current = onClose;
  useEffect(() => {
    const before = document.activeElement;
    box.current?.focus();
    const on = (e: KeyboardEvent) => {
      // Esc belongs to a dialog on top (What's new), a field being edited, or the search box first
      if (e.key !== 'Escape' || e.defaultPrevented || document.querySelector('dialog[open], .modal-backdrop')) return;
      if (e.target instanceof Element && e.target.matches('input:not([type="checkbox"]), textarea, select')) return;
      close.current();
    };
    window.addEventListener('keydown', on);
    return () => {
      window.removeEventListener('keydown', on);
      if (before instanceof HTMLElement) before.focus();
    };
  }, []);
  useEffect(() => body.current?.scrollTo(0, 0), [page]);
  const info = PAGE[page];
  return (
    <div className="setwin-back" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className="setwin" role="dialog" aria-modal="true" aria-label={t('Settings')} tabIndex={-1} ref={box}>
        <aside className="setwin-side">
          <p className="setwin-name">{t('Settings')}</p>
          <Search pages={SETTINGS_IDS.map((id) => PAGE[id])} onPick={onPick} placeholder={mark('Find a setting')} />
          <nav aria-label={t('Settings')}>
            {SETTINGS_IDS.map((id) => (
              <button key={id} type="button" className={`setwin-item${id === page ? ' active' : ''}`} aria-current={id === page ? 'page' : undefined} onClick={() => onPick(id)}>
                <PageIcon id={id} />
                <span className="setwin-label">{t(PAGE[id].name)}</span>
                <PageStamp page={id} />
                {dot(id)}
              </button>
            ))}
          </nav>
        </aside>
        <section className="setwin-main">
          <header className="setwin-head">
            <div>
              <h1>{t(info.name)}</h1>
              <p className="muted">{t(info.hint)}</p>
            </div>
            <button type="button" className="setwin-close" aria-label={t('Close')} title={t('Close')} onClick={onClose}>
              <Glyph d="M6 6l12 12M18 6 6 18" />
            </button>
          </header>
          <div className="setwin-body" ref={body}>
            <div className="setwin-page" key={page}>
              <PageChanges page={page} />
              {children}
            </div>
          </div>
        </section>
      </div>
    </div>
  );
}
