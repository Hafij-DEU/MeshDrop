// The search box (sidebar, and the top of More on a phone; Ctrl+K focuses it): finds pages by name or
// what they do, and settings rows by their label, in the language shown. Picking one opens its page
// and makes the row glow.
import { useEffect, useRef, useState } from 'react';
import { t } from '../i18n.ts';
import { FEATURE_FIND, FINDABLE, PAGE, type PageId, type PageInfo } from '../registry.ts';
import { Glyph, PageIcon } from './Kit.tsx';

interface Hit {
  page: PageId;
  /** The row's search key (absent: the page itself). */
  key?: string;
  text: string;
  /** A thing on a feature page (shown with its page's name too). */
  sub?: boolean;
}

export function Search({ pages, onPick, placeholder = 'Search' }: { pages: PageInfo[]; onPick: (page: PageId, key?: string) => void; placeholder?: string }) {
  const [q, setQ] = useState('');
  const [sel, setSel] = useState(0);
  const box = useRef<HTMLInputElement>(null);
  useEffect(() => {
    const on = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k' && box.current?.offsetParent) {
        e.preventDefault();
        box.current.focus();
        box.current.select();
      }
    };
    window.addEventListener('keydown', on);
    return () => window.removeEventListener('keydown', on);
  }, []);
  const ids = new Set(pages.map((p) => p.id));
  const words = q.trim().toLowerCase().split(/\s+/).filter(Boolean);
  const match = (...texts: string[]) => {
    const hay = texts.join(' ').toLowerCase();
    return words.every((w) => hay.includes(w));
  };
  const hits: Hit[] = words.length
    ? [
        ...pages.filter((p) => match(t(p.name), p.hint ? t(p.hint) : '', p.name)).map((p) => ({ page: p.id, text: t(p.name) })),
        ...FINDABLE.filter(([page, label, words]) => ids.has(page) && match(t(label), label, words)).map(([page, label]) => ({ page, key: label, text: t(label) })),
        ...FEATURE_FIND.filter(([page, label, words]) => ids.has(page) && match(t(label), label, words)).map(([page, label]) => ({ page, text: t(label), sub: true })),
      ].slice(0, 9)
    : [];
  const pick = (h: Hit) => {
    onPick(h.page, h.key);
    setQ('');
    box.current?.blur();
  };
  return (
    <div className="search" role="search">
      <Glyph d="M11 18a7 7 0 1 0 0-14 7 7 0 0 0 0 14zM20 20l-4-4" className="search-icon" />
      <input
        ref={box}
        type="search"
        aria-label={t('Search settings')}
        placeholder={t(placeholder)}
        value={q}
        onChange={(e) => {
          setQ(e.target.value);
          setSel(0);
        }}
        onKeyDown={(e) => {
          if (e.key === 'ArrowDown') setSel((s) => Math.min(s + 1, hits.length - 1));
          else if (e.key === 'ArrowUp') setSel((s) => Math.max(s - 1, 0));
          else if (e.key === 'Enter' && hits[sel]) pick(hits[sel]);
          else if (e.key === 'Escape') q ? setQ('') : box.current?.blur();
          else return;
          e.preventDefault();
        }}
      />
      <kbd className="search-kbd" aria-hidden="true">Ctrl K</kbd>
      {words.length > 0 && (
        <ul className="search-hits" role="listbox">
          {hits.length === 0 && <li className="muted search-none">{t('Nothing found')}</li>}
          {hits.map((h, i) => (
            <li key={`${h.page}|${h.key ?? ''}|${h.text}`} role="option" aria-selected={i === sel}>
              <button className={i === sel ? 'sel' : ''} onMouseDown={(e) => e.preventDefault()} onClick={() => pick(h)}>
                <PageIcon id={h.page} />
                <span className="search-text">
                  <span>{h.text}</span>
                  {(h.key || h.sub) && <span className="muted">{t(PAGE[h.page].name)}</span>}
                </span>
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
