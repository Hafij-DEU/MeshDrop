import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { GDriveAccessView, GDriveFileView, GDriveStateView, GDriveTransferView, GDriveVerifyReportView } from '../../shared/api.ts';
import type { Run } from '../App.tsx';
import { NewStamp } from '../components/ReleaseNotes.tsx';
import { DriveDestinationPicker } from '../components/DriveDestinationPicker.tsx';
import { Switch } from '../components/Kit.tsx';
import { PageArt } from '../components/PageArt.tsx';
import { fmtBytes, fmtTime, formatDriveUploadResult } from '../format.ts';

export type DriveSubTab = 'browse' | 'uploads' | 'downloads' | 'live' | 'history' | 'setup';
type SubTab = DriveSubTab;

import { fmtEta } from '../../shared/drive-summary.ts';
export { summarizeDrive } from '../../shared/drive-summary.ts';

interface Crumb { id: string; name: string }

const ANDROID_TOKEN_KEY = 'md.gdrive.token';
/** 'no': the phone's sign-in sees only MeshDrop's own files. Not set: signed in before 0.13.4, with full access. */
const ANDROID_FULL_KEY = 'md.gdrive.fullAccess';
/** 'yes': the phone had full access and turned it off, so it can turn it on again without asking. */
const ANDROID_HAD_FULL_KEY = 'md.gdrive.hadFullAccess';
const ANDROID_REFRESH_KEY = 'md.gdrive.refresh';
type AndroidDriveJob = {
  id: string;
  direction: 'upload' | 'download';
  fileName: string;
  totalBytes: number;
  doneBytes: number;
  status: 'active' | 'paused' | 'completed' | 'failed';
  error?: string;
  verified?: boolean;
  verifiedAlgo?: string;
  rustEngine?: boolean;
};
type AndroidDriveBridge = {
  /** `full`: the whole Drive; without it only the files MeshDrop put there. */
  gdriveAndroidAuth?: (full: boolean) => Promise<{ accessToken?: string; refreshToken?: string; expiresIn?: number; fullAccess?: boolean }>;
  /** The client ID of the person's own Google keys; '' without them. */
  gdriveAndroidOwnKeys?: () => Promise<string>;
  gdriveAndroidSetOwnKeys?: (clientId: string, clientSecret: string) => Promise<string>;
  /** The phone's request for Full Drive access; null: none. */
  gdriveAndroidRequestAccess?: (email: string, note: string) => Promise<GDriveAccessView | null>;
  gdriveAndroidCheckAccess?: () => Promise<GDriveAccessView | null>;
  gdriveAndroidRefresh?: (refreshToken: string) => Promise<{ accessToken?: string; expiresIn?: number }>;
  gdriveAndroidSetToken?: (accessToken: string, refreshToken: string) => Promise<boolean>;
  gdriveAndroidList?: (parentId: string, search: string) => Promise<GDriveFileView[]>;
  gdriveAndroidCreateFolder?: (name: string, parentId: string) => Promise<{ id: string; name: string }>;
  gdriveAndroidTransfers?: () => Promise<AndroidDriveJob[]>;
  gdriveAndroidUpload?: (uris: string[], parentId: string) => Promise<{ queued: number }>;
  gdriveAndroidDownload?: (fileId: string, fileName: string, size: number) => Promise<{ id: string; path: string }>;
  gdriveAndroidDownloadFolder?: (folderId: string, folderName: string) => Promise<{ queued: number; path: string }>;
  gdriveAndroidPause?: (id: string) => Promise<boolean>;
  gdriveAndroidResume?: (id: string) => Promise<boolean>;
  gdriveAndroidCancel?: (id: string) => Promise<boolean>;
  gdriveAndroidClearDone?: () => Promise<boolean>;
};

function HelpTip({ text }: { text: string }) {
  const [open, setOpen] = useState(false);
  return (
    <span style={{ position: 'relative', display: 'inline-flex', alignItems: 'center' }}>
      <button
        type="button"
        title={text}
        aria-label="What does this do?"
        onClick={(e) => {
          e.stopPropagation();
          setOpen((v) => !v);
        }}
        style={{
          width: 20,
          height: 20,
          padding: 0,
          borderRadius: '50%',
          fontSize: 12,
          fontWeight: 700,
          lineHeight: '18px',
          textAlign: 'center',
          opacity: 0.85,
        }}
      >
        ?
      </button>
      {open && (
        <span
          role="note"
          onClick={(e) => {
            e.stopPropagation();
            setOpen(false);
          }}
          style={{
            position: 'absolute',
            top: 26,
            left: 0,
            zIndex: 30,
            minWidth: 240,
            maxWidth: 320,
            padding: '8px 10px',
            borderRadius: 10,
            background: '#0f172a',
            color: '#f1f5f9',
            border: '1px solid rgba(148,163,184,0.35)',
            boxShadow: '0 8px 24px rgba(0,0,0,0.45)',
            fontSize: 12,
            lineHeight: 1.45,
            fontWeight: 400,
            cursor: 'pointer',
          }}
        >
          {text}
        </span>
      )}
    </span>
  );
}



function parentDirOf(p: string): string {
  const i = Math.max(p.lastIndexOf('/'), p.lastIndexOf('\\'));
  return i > 0 ? p.slice(0, i) : p;
}

async function directList(token: string, parentId: string, search?: string): Promise<GDriveFileView[]> {
  const q = search?.trim()
    ? `trashed = false and name contains '${search.trim().replace(/'/g, "\\'")}'`
    : `'${parentId}' in parents and trashed = false`;
  const u = new URL('https://www.googleapis.com/drive/v3/files');
  u.searchParams.set('q', q);
  u.searchParams.set('pageSize', '200');
  u.searchParams.set('orderBy', 'folder,name_natural');
  u.searchParams.set('fields', 'files(id,name,mimeType,size,md5Checksum,modifiedTime)');
  const r = await fetch(u.toString(), { headers: { Authorization: `Bearer ${token}` } });
  const j = (await r.json()) as { files?: Array<Record<string, string>>; error?: { message?: string } };
  if (!r.ok) throw new Error(j.error?.message || `Drive error (${r.status})`);
  return (j.files ?? []).map((f) => ({
    id: f.id ?? '',
    name: f.name ?? '',
    mimeType: f.mimeType ?? '',
    size: Number(f.size ?? 0),
    md5Checksum: f.md5Checksum,
    modifiedTime: f.modifiedTime,
    isFolder: f.mimeType === 'application/vnd.google-apps.folder',
  }));
}

const HIDE_DONE_KEY = 'md.gdrive.hideDoneBatches';

function BatchQueueView({
  direction,
  labelOverride,
  items,
  selectedBatch,
  onSelectBatch,
  onOpenHistory,
  onVerifyBatch,
  verifying,
  run,
  setGd,
}: {
  direction: 'upload' | 'download';
  labelOverride?: string;
  items: GDriveTransferView[];
  selectedBatch: string;
  onSelectBatch: (b: string) => void;
  onOpenHistory?: () => void;
  onVerifyBatch?: (localDir: string, driveFolderId: string, driveFolderName: string) => void;
  verifying?: boolean;
  run: Run;
  setGd: (s: GDriveStateView) => void;
}) {
  const desktopApi = window.meshdrop.gdriveState ? window.meshdrop : null;
  const [hideDoneFiles, setHideDoneFiles] = useState<boolean>(() => localStorage.getItem(HIDE_DONE_KEY) !== '0');
  const toggleHideDoneFiles = () => {
    setHideDoneFiles((prev) => {
      const next = !prev;
      try {
        localStorage.setItem(HIDE_DONE_KEY, next ? '1' : '0');
      } catch {
        /* ignore */
      }
      return next;
    });
  };
  const rank = (s: string) => (s === 'active' ? 0 : s === 'paused' ? 1 : s === 'failed' ? 2 : 3);

  // Group into distinct upload/download batches; only unfinished batches live on the active screen
  // (100% completed folders move automatically to the dedicated History tab)
  const batchMap = new Map<string, { id: string; name: string; priority: number; items: GDriveTransferView[] }>();
  for (const t of items) {
    const key = t.batchId || t.id;
    let entry = batchMap.get(key);
    if (!entry) {
      entry = { id: key, name: t.batchName || t.fileName, priority: t.priority ?? 0, items: [] };
      batchMap.set(key, entry);
    } else if ((t.priority ?? 0) > entry.priority) {
      entry.priority = t.priority ?? 0;
    }
    entry.items.push(t);
  }
  const batches = Array.from(batchMap.values()).sort((a, b) => {
    const aLive = a.items.some((x) => x.status === 'active' || x.status === 'paused' || x.status === 'failed') ? 0 : 1;
    const bLive = b.items.some((x) => x.status === 'active' || x.status === 'paused' || x.status === 'failed') ? 0 : 1;
    if (aLive !== bLive) return aLive - bLive;
    return b.priority - a.priority;
  });
  const completedBatches = batches.filter((b) => b.items.every((x) => x.status === 'completed'));
  const unfinishedBatches = batches.filter((b) => b.items.some((x) => x.status !== 'completed'));
  const unfinishedItems = unfinishedBatches.flatMap((b) => b.items);
  const activeTab = selectedBatch !== 'all' && unfinishedBatches.some((b) => b.id === selectedBatch) ? selectedBatch : 'all';
  const activeBatch = activeTab !== 'all' ? batchMap.get(activeTab) : undefined;
  const scopeItems = activeTab === 'all' ? unfinishedItems : activeBatch?.items ?? [];
  const completedInScope = scopeItems.filter((t) => t.status === 'completed').length;
  const visible = (hideDoneFiles ? scopeItems.filter((t) => t.status !== 'completed') : scopeItems)
    .slice()
    .sort((a, b) => rank(a.status) - rank(b.status) || (b.priority ?? 0) - (a.priority ?? 0));
  const [filePage, setFilePage] = useState(0);
  useEffect(() => setFilePage(0), [hideDoneFiles, activeTab]);
  const filesPerPage = 100;
  const lastFilePage = Math.max(0, Math.ceil(visible.length / filesPerPage) - 1);
  const currentFilePage = Math.min(filePage, lastFilePage);
  const setPrio = (batchId: string, batchName: string, prio: number) => {
    if (!desktopApi?.gdriveSetBatchPriority) return;
    const tag = prio > 0 ? 'High priority (uploading first)' : prio < 0 ? 'Low priority (background)' : 'Normal priority';
    void run(async () => setGd(await desktopApi.gdriveSetBatchPriority!(batchId, prio)), `${batchName}: ${tag}`);
  };

  const ongoing = scopeItems.filter((t) => t.status === 'active' || t.status === 'paused');
  // Sum across ALL files in the active batch(es) (completed + ongoing) so total size and progress never drop as files finish
  const totalBytes = scopeItems.reduce((s, t) => s + t.totalBytes, 0);
  const doneBytes = scopeItems.reduce((s, t) => s + (t.status === 'completed' ? t.totalBytes : t.doneBytes), 0);
  const speedBps = ongoing.reduce((s, t) => s + (t.status === 'active' ? t.speedBps : 0), 0);
  const pct = totalBytes > 0 ? Math.min(100, (doneBytes / totalBytes) * 100) : 0;
  const eta = fmtEta(totalBytes - doneBytes, speedBps);
  const label = labelOverride ?? (direction === 'upload' ? 'Upload' : 'Download');

  if (unfinishedBatches.length === 0) {
    return (
      <div className="card row space" style={{ flexWrap: 'wrap', gap: 8 }}>
        <p className="muted" style={{ margin: 0 }}>
          {completedBatches.length > 0
            ? `No active ${label.toLowerCase()}s right now. ${completedBatches.length} completed folder${completedBatches.length === 1 ? '' : 's'} moved to History.`
            : `No active ${label.toLowerCase()}s. Open Online Drive to start a fast parallel ${direction} (survives PC restarts automatically).`}
        </p>
        {completedBatches.length > 0 && onOpenHistory && (
          <button type="button" className="gdrive-btn-sm" onClick={onOpenHistory}>
            View History ({completedBatches.length})
          </button>
        )}
      </div>
    );
  }

  return (
    <div>
      {/* Per-batch tabs (active/paused folders only; finished folders live in History) */}
      <div className="row" style={{ gap: 6, flexWrap: 'wrap', marginBottom: 12, alignItems: 'center' }}>
        <button className={activeTab === 'all' ? 'primary' : ''} onClick={() => onSelectBatch('all')}>
          All Active ({unfinishedItems.filter((t) => t.status !== 'completed').length})
        </button>
        {unfinishedBatches.map((b) => {
          const bActive = b.items.some((x) => x.status === 'active');
          const bPaused = !bActive && b.items.some((x) => x.status === 'paused');
          const bDone = b.items.filter((x) => x.status === 'completed').length;
          const prioBadge = b.priority > 0 ? '⚡ ' : b.priority < 0 ? '↓ ' : '';
          return (
            <button key={b.id} className={activeTab === b.id ? 'primary' : ''} onClick={() => onSelectBatch(b.id)}>
              {prioBadge}
              {b.name} ({bDone}/{b.items.length})
              {bActive ? ' • Live' : bPaused ? ' • Paused' : ''}
            </button>
          );
        })}
        <div className="row" style={{ marginInlineStart: 'auto', gap: 6 }}>
          {completedInScope > 0 && (
            <button
              type="button"
              className="gdrive-btn-sm"
              onClick={toggleHideDoneFiles}
              title="Hide or show individual completed files inside active batches"
            >
              {hideDoneFiles ? `Show ${completedInScope} done files` : `Hide done files (${completedInScope})`}
            </button>
          )}
          {completedBatches.length > 0 && onOpenHistory && (
            <button type="button" className="gdrive-btn-sm" onClick={onOpenHistory}>
              History ({completedBatches.length})
            </button>
          )}
        </div>
      </div>

      {/* Compact Overall / Batch summary bar */}
      <div className="card gdrive-summary-card">
        <div className="gdrive-summary-left">
          <div className="gdrive-summary-line">
            <strong>
              {activeTab === 'all' ? `Overall ${label} Progress` : `${label}: ${batchMap.get(activeTab)?.name}`}
            </strong>
            <span className="muted gdrive-summary-meta">
              {ongoing.length > 0 ? (
                <>
                  <strong>{pct.toFixed(1)}%</strong> · {fmtBytes(doneBytes)} / {fmtBytes(totalBytes)}
                  {speedBps > 0 ? ` · ${fmtBytes(speedBps)}/s` : ''}
                  {eta ? ` · ${eta}` : ''}
                </>
              ) : (
                `${visible.length} item(s) finished`
              )}
            </span>
          </div>
          {ongoing.length > 0 && (
            <div className="gdrive-slim-bar">
              <span style={{ width: `${Math.max(1.5, pct)}%` }} />
            </div>
          )}
        </div>

        <div className="row gdrive-summary-actions">
          {activeTab !== 'all' && activeBatch ? (
            <>
              {desktopApi?.gdriveSetBatchPriority && visible.some((t) => t.status !== 'completed') && (
                <div className="gdrive-prio-seg" role="group" aria-label="Batch priority">
                  <button
                    className={activeBatch.priority > 0 ? 'on' : ''}
                    onClick={() => setPrio(activeBatch.id, activeBatch.name, 2)}
                    title="Upload/download first (preempts lower-priority batches after current chunk)"
                  >
                    {activeBatch.priority > 0 ? '✓ High' : 'High'}
                  </button>
                  <button
                    className={activeBatch.priority === 0 ? 'on' : ''}
                    onClick={() => setPrio(activeBatch.id, activeBatch.name, 0)}
                  >
                    {activeBatch.priority === 0 ? '✓ Normal' : 'Normal'}
                  </button>
                  <button
                    className={activeBatch.priority < 0 ? 'on' : ''}
                    onClick={() => setPrio(activeBatch.id, activeBatch.name, -1)}
                  >
                    {activeBatch.priority < 0 ? '✓ Low' : 'Low'}
                  </button>
                </div>
              )}
              {desktopApi?.gdrivePauseBatch && visible.some((t) => t.status === 'active') && (
                <button className="gdrive-btn-sm" onClick={() => void run(async () => setGd(await desktopApi.gdrivePauseBatch!(activeTab)), `Paused ${activeBatch.name}`)}>
                  ⏸ Pause
                </button>
              )}
              {desktopApi?.gdriveResumeBatch && visible.some((t) => t.status === 'paused' || t.status === 'failed') && (
                <button className="primary gdrive-btn-sm" onClick={() => void run(async () => setGd(await desktopApi.gdriveResumeBatch!(activeTab)), `Resumed ${activeBatch.name}`)}>
                  ▶ Resume
                </button>
              )}
              {direction === 'upload' && desktopApi?.gdriveRemoveUploadBatch && (
                <button className="danger" type="button" onClick={() => void run(async () => {
                  const next = await desktopApi.gdriveRemoveUploadBatch!(activeTab, activeBatch.name);
                  if (!next) return;
                  setGd(next);
                  return 'Upload removed.';
                })}>Remove</button>
              )}
              {desktopApi?.gdriveCancelBatch && visible.some((t) => t.status !== 'completed') && (
                <button
                  className="danger gdrive-btn-sm"
                  onClick={() => {
                    if (!window.confirm(`Cancel only "${activeBatch.name}"? Other uploads/downloads will keep running.`)) return;
                    void run(async () => setGd(await desktopApi.gdriveCancelBatch!(activeTab)), `Cancelled ${activeBatch.name}`);
                  }}
                >
                  ✕ Cancel
                </button>
              )}
              {desktopApi?.gdriveClearCompleted && visible.every((t) => t.status === 'completed') && (
                <button
                  className="gdrive-btn-sm"
                  onClick={() =>
                    void run(async () => {
                      setGd(await desktopApi.gdriveClearCompleted!(direction, activeBatch.id));
                      onSelectBatch('all');
                    }, `Cleared completed batch "${activeBatch.name}" from list`)
                  }
                  title="Remove this finished folder from the transfer history list (does not delete any files)"
                >
                  Clear Finished
                </button>
              )}
              {direction === 'upload' && onVerifyBatch && (() => {
                const withRoot = activeBatch.items.find((x) => x.batchRootLocal && x.batchRootDriveId);
                if (!withRoot?.batchRootLocal || !withRoot.batchRootDriveId) return null;
                return (
                  <button
                    className="gdrive-btn-sm"
                    disabled={verifying}
                    onClick={() => onVerifyBatch(withRoot.batchRootLocal!, withRoot.batchRootDriveId!, activeBatch.name)}
                    title="Recursively verify every file in this local folder against Google Drive using SHA-256 checksums"
                  >
                    {verifying ? 'Verifying…' : '🛡️ Verify SHA-256'}
                  </button>
                );
              })()}
            </>
          ) : (
            <>
              {desktopApi?.gdrivePauseAll && visible.some((t) => t.status === 'active') && (
                <button className="gdrive-btn-sm" onClick={() => void run(async () => setGd(await desktopApi.gdrivePauseAll!()), 'Paused all')}>
                  ⏸ Pause All
                </button>
              )}
              {desktopApi?.gdriveResumeAll && visible.some((t) => t.status === 'paused' || t.status === 'failed') && (
                <button className="primary gdrive-btn-sm" onClick={() => void run(async () => setGd(await desktopApi.gdriveResumeAll!()), 'Resumed all')}>
                  ▶ Resume All
                </button>
              )}
              {desktopApi?.gdriveCancelAll && scopeItems.some((t) => t.status !== 'completed') && (
                <button
                  className="danger gdrive-btn-sm"
                  onClick={() => {
                    if (!window.confirm('Cancel all active/paused transfers?')) return;
                    void run(async () => setGd(await desktopApi.gdriveCancelAll!()), 'Cancelled all');
                  }}
                >
                  ✕ Cancel All
                </button>
              )}
            </>
          )}
        </div>
      </div>

      {/* Compact Batch Priority Queue card (All tab, 2+ unfinished batches) */}
      {activeTab === 'all' && desktopApi?.gdriveSetBatchPriority && unfinishedBatches.length > 1 && (
        <div className="card gdrive-prio-card">
          <div className="gdrive-prio-head">
            <strong>Batch Priority Queue</strong>
            <HelpTip text="Set any batch to High to upload/download it first. Lower-priority batches yield cleanly after their current chunk and auto-resume when it completes." />
          </div>
          <div className="gdrive-prio-list">
            {unfinishedBatches.map((b) => {
              const bDone = b.items.filter((x) => x.status === 'completed').length;
              const bTotalBytes = b.items.reduce((s, x) => s + x.totalBytes, 0);
              const bDoneBytes = b.items.reduce((s, x) => s + (x.status === 'completed' ? x.totalBytes : x.doneBytes), 0);
              const bPct = bTotalBytes > 0 ? Math.min(100, (bDoneBytes / bTotalBytes) * 100) : (bDone / Math.max(1, b.items.length)) * 100;
              const isLiveSync = b.id.startsWith('live:');
              return (
                <div key={b.id} className="gdrive-prio-row">
                  <button type="button" className="gdrive-prio-name" onClick={() => onSelectBatch(b.id)} title={`Open ${b.name} tab`}>
                    <span className="gdrive-prio-ico" aria-hidden="true">
                      {b.priority > 0 ? (
                        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                          <path d="M13 2L3 14h9l-1 8 10-12h-9l1-8z" />
                        </svg>
                      ) : isLiveSync ? (
                        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                          <path d="M4 12a8 8 0 0 1 14-5.3M20 4v4h-4M20 12a8 8 0 0 1-14 5.3M4 20v-4h4" />
                        </svg>
                      ) : (
                        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                          <path d="M3 7a2 2 0 0 1 2-2h5l2 2h7a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z" />
                        </svg>
                      )}
                    </span>
                    <span className="gdrive-prio-label">
                      {b.name} ({bDone}/{b.items.length})
                    </span>
                  </button>

                  <span className="gdrive-prio-stats muted">
                    <strong>{bPct.toFixed(1)}%</strong> ({fmtBytes(bDoneBytes)} / {fmtBytes(bTotalBytes)})
                  </span>

                  <div className="gdrive-slim-bar gdrive-prio-bar" aria-label={`${bPct.toFixed(1)}%`}>
                    <span style={{ width: `${Math.max(2, bPct)}%` }} />
                  </div>

                  <div className="gdrive-prio-seg" role="group" aria-label={`Priority for ${b.name}`}>
                    <button className={b.priority > 0 ? 'on' : ''} onClick={() => setPrio(b.id, b.name, 2)}>
                      {b.priority > 0 ? '✓ High' : 'High'}
                    </button>
                    <button className={b.priority === 0 ? 'on' : ''} onClick={() => setPrio(b.id, b.name, 0)}>
                      {b.priority === 0 ? '✓ Normal' : 'Normal'}
                    </button>
                    <button className={b.priority < 0 ? 'on' : ''} onClick={() => setPrio(b.id, b.name, -1)}>
                      {b.priority < 0 ? '✓ Low' : 'Low'}
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        </div>
      )}

      {/* Individual files in this tab (active at top, completed at bottom) */}
      <ul className="list">
        {visible.slice(currentFilePage * filesPerPage, (currentFilePage + 1) * filesPerPage).map((t) => {
          const fPct = t.totalBytes > 0 ? Math.min(100, (t.doneBytes / t.totalBytes) * 100) : t.status === 'completed' ? 100 : 0;
          const fEta = t.status === 'active' ? fmtEta(t.totalBytes - t.doneBytes, t.speedBps) : '';
          return (
            <li key={t.id} className="card" style={{ marginBottom: 8, opacity: t.status === 'completed' ? 0.72 : 1 }}>
              <div className="row space" style={{ flexWrap: 'wrap', gap: 6 }}>
                <span className="row" style={{ gap: 6, alignItems: 'center' }}>
                  <strong>{t.fileName}</strong>
                  {t.verified === 'sha256' && (
                    <span className="badge" style={{ background: 'rgba(16,185,129,0.16)', color: '#059669', fontSize: 11, fontWeight: 700 }} title={t.verifiedHash ? `SHA-256: ${t.verifiedHash}` : 'SHA-256 verified'}>
                      ✓ SHA-256
                    </span>
                  )}
                  {t.verified === 'md5' && (
                    <span className="badge" style={{ background: 'rgba(16,185,129,0.16)', color: '#059669', fontSize: 11, fontWeight: 700 }} title={t.verifiedHash ? `MD5: ${t.verifiedHash}` : 'MD5 verified'}>
                      ✓ MD5
                    </span>
                  )}
                  {t.verified === 'mismatch' && (
                    <span className="badge" style={{ background: 'rgba(239,68,68,0.16)', color: '#dc2626', fontSize: 11, fontWeight: 700 }}>
                      ✕ Checksum mismatch
                    </span>
                  )}
                </span>
                <span className="muted">
                  {t.status} · <strong>{fPct.toFixed(1)}%</strong> ({fmtBytes(t.doneBytes)} / {fmtBytes(t.totalBytes)})
                  {t.speedBps > 0 ? ` · ${fmtBytes(t.speedBps)}/s` : ''}
                  {fEta ? ` · ${fEta}` : ''}
                </span>
              </div>
              <div className="muted" style={{ fontSize: 12, marginTop: 4 }}>
                {direction === 'upload' ? (
                  <>
                    From: <code>{parentDirOf(t.localPath)}</code>
                    {t.driveFolderName ? <> → To: <strong>{t.driveFolderName}</strong></> : null}
                  </>
                ) : (
                  <>
                    From: <strong>{t.driveFolderName || 'Google Drive'}</strong> → To: <code>{parentDirOf(t.localPath)}</code>
                  </>
                )}
              </div>
              <div style={{ width: '100%', height: 7, borderRadius: 999, background: 'rgba(148,163,184,0.2)', overflow: 'hidden', marginTop: 8 }}>
                <div style={{ width: `${fPct}%`, height: '100%', background: 'linear-gradient(90deg,#3b82f6,#10b981)', transition: 'width 0.25s' }} />
              </div>
              <div className="muted" style={{ fontSize: 12, marginTop: 6 }}>
                {t.message}
                {t.deleteLocalAfter ? ' · Auto-delete local after MD5 verify' : ''}
              </div>
              <div className="row" style={{ marginTop: 8, gap: 6 }}>
                {t.status === 'active' && desktopApi?.gdrivePause && (
                  <button onClick={() => void run(async () => setGd(await desktopApi.gdrivePause!(t.id)))}>Pause</button>
                )}
                {(t.status === 'paused' || t.status === 'failed') && desktopApi?.gdriveResume && (
                  <button className="primary" onClick={() => void run(async () => setGd(await desktopApi.gdriveResume!(t.id)))}>
                    Resume
                  </button>
                )}
                {desktopApi?.gdriveRemoveTransfer && (
                  <button onClick={() => void run(async () => setGd(await desktopApi.gdriveRemoveTransfer!(t.id)))}>Remove</button>
                )}
              </div>
            </li>
          );
        })}
      </ul>
      {lastFilePage > 0 && (
        <div className="row">
          <button disabled={currentFilePage === 0} onClick={() => setFilePage(currentFilePage - 1)}>Previous files</button>
          <span>{currentFilePage + 1} / {lastFilePage + 1}</span>
          <button disabled={currentFilePage === lastFilePage} onClick={() => setFilePage(currentFilePage + 1)}>Next files</button>
        </div>
      )}
    </div>
  );
}

/** Which access this Drive has. Full access opens the pop-up with the two ways to get it. */
function DriveAccess({ full, own, access, signedIn, onChange, onGet, onCheck }: {
  full: boolean; own: boolean; access?: GDriveAccessView; signedIn: boolean; onChange: () => void; onGet?: () => void; onCheck: () => void;
}) {
  const accepted = access?.state === 'accepted';
  const badge = full || own || !access ? '' : access.state === 'waiting' ? 'Waiting for an answer' : accepted ? 'Accepted' : 'Declined';
  return (
    <div className="gd-access">
      <div className="gd-access-row">
        <div className="grow">
          <strong>Full Drive access</strong>
          {badge && <span className="gd-account-badge">{badge}</span>}
          <p className="muted">
            {full && signedIn
              ? 'On. Reefora Drop can show, download, sync and mount everything on this Drive.'
              : 'Off. You have free access: Reefora Drop sees only the files and folders that it put on this Drive.'}
          </p>
          {!full && !own && accepted && access.asked > 0 && <p>Your request was accepted. Turn it on to sign in with Google once more.</p>}
          {!full && !own && access?.state === 'waiting' && <p>You asked on {new Date(access.asked).toLocaleDateString()}. The developer has not answered yet.</p>}
        </div>
        {signedIn && (full || own || accepted || !onGet) ? (
          <Switch checked={full} onChange={onChange} label="Full Drive access" />
        ) : (
          <div className="gd-access-buttons">
            {access?.state === 'waiting' && <button type="button" onClick={onCheck}>Check for an answer</button>}
            {onGet && !own && <button type="button" className={access?.state === 'waiting' ? '' : 'primary'} onClick={onGet}>Get full access</button>}
          </div>
        )}
      </div>
    </div>
  );
}

/** The pop-up: what free and full access are, and the two ways to full access, each in detail. */
function GetAccessDialog({ access, email, needsSignIn, onAsk, onSaveKeys, onCancel }: {
  access?: GDriveAccessView; email?: string; needsSignIn: boolean; onAsk?: (email: string, note: string) => void; onSaveKeys?: (clientId: string, clientSecret: string) => void; onCancel: () => void;
}) {
  const [way, setWay] = useState<'' | 'apply' | 'keys'>('');
  const [mail, setMail] = useState('');
  const [note, setNote] = useState('');
  const box = useRef<HTMLDivElement>(null);
  const waiting = access?.state === 'waiting';
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onCancel();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [onCancel]);
  useEffect(() => {
    box.current?.focus();
    if (box.current) box.current.scrollTop = 0;
  }, [way]);
  return (
    <div className="modal-backdrop">
      <div role="dialog" aria-modal="true" aria-labelledby="gd-get-title" tabIndex={-1} ref={box} className="modal gd-get">
        <h2 id="gd-get-title">{way === 'apply' ? 'Apply for full access' : way === 'keys' ? 'Use your own Google keys' : 'Get full Drive access'}</h2>
        {way === '' && (
          <>
            <div className="gd-get-compare">
              <section>
                <h3>Free access <span className="gd-account-badge">You have this</span></h3>
                <ul>
                  <li className="yes">Upload files and folders to your Drive</li>
                  <li className="yes">See and download what Reefora Drop uploaded</li>
                  <li className="yes">Live Sync into folders that Reefora Drop made</li>
                  <li className="yes">No limit on people, no request, no warning from Google</li>
                  <li className="no">Your other Drive files and folders</li>
                </ul>
              </section>
              <section>
                <h3>Full access</h3>
                <ul>
                  <li className="yes">Everything in free access</li>
                  <li className="yes">See and download every file on your Drive</li>
                  <li className="yes">Upload and Live Sync into any folder</li>
                  <li className="yes">Open your whole Drive as a folder on a computer</li>
                </ul>
              </section>
            </div>
            <p className="gd-get-limit">
              <strong>Only 100 people can get full access through Reefora Drop.</strong> That is Google’s limit. Your own Google keys do not count towards it and
              are free too, so we recommend them.
            </p>
            <div className="gd-get-ways">
              {onSaveKeys && (
                <section className="best">
                  <h3>Use your own Google keys <span className="gd-account-badge">Recommended</span></h3>
                  <p className="muted">Free, no bank card. No waiting, and nobody has to accept you.</p>
                  <ol>
                    <li>You make a free project at Google. Every step is explained.</li>
                    <li>You copy its two keys into Reefora Drop. They stay on this device.</li>
                    <li>You sign in with Google, with full access.</li>
                  </ol>
                  <button type="button" className="primary" onClick={() => setWay('keys')}>Show me how</button>
                </section>
              )}
              {onAsk && (
                <section>
                  <h3>Apply for access</h3>
                  <p className="muted">Free, nothing to set up. You take one of the 100 places and wait for an answer.</p>
                  <ol>
                    <li>You send your Google address and a short message.</li>
                    <li>The developer accepts or declines it.</li>
                    <li>The answer shows here. If it is yes, you turn on full access and sign in with Google once more.</li>
                  </ol>
                  <button type="button" onClick={() => setWay('apply')}>{waiting ? 'See my request' : 'Apply'}</button>
                </section>
              )}
            </div>
          </>
        )}
        {way === 'apply' && (waiting ? (
          <p>Your request is sent. The developer accepts or declines it, and the answer shows in Google Drive › Setup. You can close this and go on with free access.</p>
        ) : needsSignIn ? (
          <p>Sign in with Google first. Free access is enough. Then come back here and apply with that account.</p>
        ) : (
          <form
            className="gd-keys-form"
            onSubmit={(e) => {
              e.preventDefault();
              onAsk!(email ?? mail, note);
            }}
          >
            {access?.state === 'declined' && <p>Your last request was declined. You can ask again or use your own Google keys.</p>}
            {!email && (
              <label>
                Your Google address
                <input type="email" required maxLength={254} value={mail} onChange={(e) => setMail(e.target.value)} placeholder="name@gmail.com" autoComplete="email" />
              </label>
            )}
            <label>
              Who you are and what you need it for (optional)
              <textarea rows={3} value={note} maxLength={300} onChange={(e) => setNote(e.target.value)} />
            </label>
            <p className="muted">Sends {email ? <strong>{email}</strong> : 'this address'} and your message to the developer. Nothing from your Drive is sent.</p>
            <button type="submit" className="primary">Send request</button>
          </form>
        ))}
        {way === 'keys' && <OwnKeysGuide onSave={onSaveKeys!} />}
        <div className="row gd-signout-actions">
          {way !== '' && <button type="button" onClick={() => setWay('')}>Back</button>}
          <button type="button" onClick={onCancel}>Close</button>
        </div>
      </div>
    </div>
  );
}

/** Says what changes before the person signs in again with more or less access. */
function AccessDialog({ full, own, onCancel, onConfirm }: { full: boolean; own: boolean; onCancel: () => void; onConfirm: () => void }) {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onCancel();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [onCancel]);
  return (
    <div className="modal-backdrop" onClick={onCancel}>
      <div role="alertdialog" aria-modal="true" aria-labelledby="gd-access-title" className="modal gd-signout" onClick={(e) => e.stopPropagation()}>
        <h2 id="gd-access-title">{full ? 'Turn on Full Drive access?' : 'Turn off Full Drive access?'}</h2>
        {full ? (
          <>
            <p>Reefora Drop can then show, download, sync and mount everything on your Drive, not only what it put there. You sign in with Google once more.</p>
            {own ? (
              <p>
                You use your own Google keys. If Google shows “Google hasn’t verified this app”, choose <strong>Advanced</strong>, then{' '}
                <strong>Go to</strong> the name you gave your project.
              </p>
            ) : (
              <p>
                Google has not checked Reefora Drop yet, so it first shows “Google hasn’t verified this app”. Choose <strong>Advanced</strong>, then{' '}
                <strong>Go to MeshDrop</strong>.
              </p>
            )}
          </>
        ) : (
          <p>
            You sign in once more, and Reefora Drop then sees only the files and folders it put on this Drive. Live Sync and uploads into other folders stop
            working. Nothing on your Drive is deleted.
          </p>
        )}
        <div className="row gd-signout-actions">
          <button type="button" autoFocus onClick={onCancel}>Cancel</button>
          <button type="button" className="primary" onClick={onConfirm}>Continue to Google</button>
        </div>
      </div>
    </div>
  );
}

/** The keys in use, with the ways to sign in with them or remove them. */
function OwnKeys({ saved, onSignIn, onRemove }: { saved: string; onSignIn: () => void; onRemove: () => void }) {
  return (
    <div className="gd-access">
      <strong>Your own Google keys</strong><span className="gd-account-badge">On</span>
      <p className="muted">New sign-ins use your own Google project, with Full Drive access.</p>
      <p className="gd-keys-id"><code>{saved}</code></p>
      <div className="row" style={{ gap: 8, flexWrap: 'wrap' }}>
        <button type="button" className="primary" onClick={onSignIn}>Sign in with my keys</button>
        <button type="button" onClick={onRemove}>Remove my keys</button>
      </div>
      <p className="muted">If you remove them, new sign-ins use Reefora Drop’s keys again. Accounts already signed in stay signed in.</p>
    </div>
  );
}

/** How to get the person's own Google client instead of the app's: full access without the app's limit on people. */
function OwnKeysGuide({ onSave }: { onSave: (clientId: string, clientSecret: string) => void }) {
  const [id, setId] = useState('');
  const [secret, setSecret] = useState('');
  const [many, setMany] = useState(false);
  const link = (href: string, text: string) => <a href={href} target="_blank" rel="noreferrer">{text}</a>;
  const driveApi = link('https://console.cloud.google.com/apis/library/drive.googleapis.com', 'Google Drive API');
  const copyNow = <><strong>Copy both into the boxes below before you close that window.</strong> Google shows the full secret only once.</>;
  return (
    <>
      <p className="muted">Get Full Drive access through a free Google project of your own. Nobody has to approve it. The keys stay on this device.</p>
      <div className="gd-keys-ways" role="group" aria-label="Who will sign in">
        <button type="button" aria-pressed={!many} onClick={() => setMany(false)}>One Google account (easiest)</button>
        <button type="button" aria-pressed={many} onClick={() => setMany(true)}>Several accounts</button>
      </div>
      {many ? (
        <ol className="gd-keys-steps">
          <li>Open {link('https://console.cloud.google.com/projectcreate', 'Google Cloud')} and sign in. Type any project name and choose <strong>Create</strong>.</li>
          <li>Open the {driveApi}. Check that your project’s name is at the top, then choose <strong>Enable</strong>.</li>
          <li>Open {link('https://console.cloud.google.com/auth/overview', 'Google Auth Platform')} and choose <strong>Get started</strong>. Type any app name, pick your own email and choose <strong>Next</strong>.</li>
          <li>Under Audience, pick <strong>External</strong>. Then type your email as the contact, accept Google’s policy and choose <strong>Create</strong>.</li>
          <li>Open {link('https://console.cloud.google.com/auth/audience', 'Audience')} and choose <strong>Publish app</strong>. Without this, Google signs you out every 7 days.</li>
          <li>Open {link('https://console.cloud.google.com/auth/clients', 'Clients')} and choose <strong>Create client</strong>. As the application type pick <strong>Desktop app</strong>, also for a phone. Choose <strong>Create</strong>.</li>
          <li>Google now shows the client ID and the client secret. {copyNow}</li>
          <li>Choose <strong>Save and sign in</strong>. If Google shows “Google hasn’t verified this app”, choose <strong>Advanced</strong>, then <strong>Go to</strong> your app’s name.</li>
        </ol>
      ) : (
        <ol className="gd-keys-steps">
          <li>Open {link('https://console.cloud.google.com/auth/overview/personal', 'Google’s Personal mode page')}. Sign in with the account whose Drive you want here: only that account can use these keys.</li>
          <li>Select a project or create one. Any name is fine.</li>
          <li>As the application type pick <strong>Desktop app</strong>, also for a phone.</li>
          <li>Accept Google’s terms and choose <strong>Continue</strong>.</li>
          <li>Google now shows the client ID and the client secret. {copyNow}</li>
          <li>Open the {driveApi}. Check that your project’s name is at the top, then choose <strong>Enable</strong>.</li>
          <li>Choose <strong>Save and sign in</strong> and pick the same Google account.</li>
        </ol>
      )}
      <form
        className="gd-keys-form"
        onSubmit={(e) => {
          e.preventDefault();
          onSave(id, secret);
        }}
      >
        <label>
          Client ID
          <input value={id} onChange={(e) => setId(e.target.value)} placeholder="….apps.googleusercontent.com" autoComplete="off" spellCheck={false} />
        </label>
        <label>
          Client secret
          <input type="password" value={secret} onChange={(e) => setSecret(e.target.value)} autoComplete="off" />
        </label>
        <button type="submit" className="primary" disabled={!id.trim() || !secret.trim()}>Save and sign in</button>
      </form>
      <div className="gd-keys-help">
        <strong>If it does not work</strong>
        <ul>
          <li><strong>invalid_client:</strong> one of the two keys is not copied completely. Paste both again.</li>
          <li><strong>access_denied:</strong> you picked a Google account that may not use these keys, or you did not allow the access.</li>
          <li><strong>“API has not been used” or “disabled”:</strong> the Google Drive API is still off for this project. Turn it on, wait a few minutes and try again.</li>
          <li><strong>Lost the secret?</strong> Create a new client in {link('https://console.cloud.google.com/auth/clients', 'Clients')} and use its two keys.</li>
        </ul>
      </div>
    </>
  );
}

type SignOutTarget = { email?: string; all?: boolean };

/**
 * Asks twice before signing out: first what it means, then a final confirmation whose button
 * unlocks after a short wait, so a stray click cannot sign anyone out.
 */
function SignOutDialog({ target, onCancel, onConfirm }: { target: SignOutTarget; onCancel: () => void; onConfirm: () => void }) {
  const [step, setStep] = useState<1 | 2>(1);
  const [wait, setWait] = useState(3);
  useEffect(() => {
    if (step !== 2 || wait <= 0) return;
    const id = setTimeout(() => setWait((w) => w - 1), 1000);
    return () => clearTimeout(id);
  }, [step, wait]);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onCancel();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [onCancel]);
  const who = target.all ? (target.email ? target.email : 'all Google accounts') : target.email;
  return (
    <div className="modal-backdrop" onClick={onCancel}>
      <div role="alertdialog" aria-modal="true" aria-labelledby="gd-signout-title" className="modal gd-signout" onClick={(e) => e.stopPropagation()}>
        {step === 1 ? (
          <>
            <h2 id="gd-signout-title">Sign out of {who}?</h2>
            <p>
              Reefora Drop will forget this sign-in and ask Google to cancel it. Uploads, downloads and Live Sync for
              {target.all ? ' these accounts' : ' this account'} stop until you sign in again. Files already on Drive or on this PC are not touched.
            </p>
            <div className="row gd-signout-actions">
              <button type="button" className="primary" autoFocus onClick={onCancel}>Keep me signed in</button>
              <button type="button" className="danger" onClick={() => setStep(2)}>Continue</button>
            </div>
          </>
        ) : (
          <>
            <h2 id="gd-signout-title">Are you sure?</h2>
            <p>
              This is the last step. To use {target.all ? 'these accounts' : 'this account'} again you will have to sign in with Google again.
            </p>
            <div className="row gd-signout-actions">
              <button type="button" className="primary" autoFocus onClick={onCancel}>Cancel</button>
              <button type="button" className="danger" disabled={wait > 0} onClick={onConfirm}>
                {wait > 0 ? `Yes, sign out (${wait})` : 'Yes, sign out'}
              </button>
            </div>
          </>
        )}
      </div>
    </div>
  );
}

export function GoogleDrive({ run, initialTab }: { run: Run; initialTab?: { tab: DriveSubTab; seq: number } }) {
  const [signOut, setSignOut] = useState<SignOutTarget | null>(null);
  const [accessTo, setAccessTo] = useState<boolean | null>(null);
  const [androidFull, setAndroidFull] = useState(() => localStorage.getItem(ANDROID_FULL_KEY) !== 'no');
  const desktopApi = window.meshdrop.gdriveState ? window.meshdrop : null;
  const [subTab, setSubTab] = useState<SubTab>(initialTab?.tab ?? 'browse');
  useEffect(() => {
    if (initialTab?.tab) setSubTab(initialTab.tab);
  }, [initialTab?.seq, initialTab?.tab]);
  const [selectedUploadBatch, setSelectedUploadBatch] = useState('all');
  const [selectedDownloadBatch, setSelectedDownloadBatch] = useState('all');
  const [selectedSyncBatch, setSelectedSyncBatch] = useState('all');
  const [liveSyncOpen, setLiveSyncOpen] = useState(false);
  const [liveSyncSource, setLiveSyncSource] = useState<string | null>(null);
  const [liveSyncMode, setLiveSyncMode] = useState<'mirror' | 'update-keep-deleted' | 'keep-all-numbered'>('update-keep-deleted');
  const [liveSyncProtection, setLiveSyncProtection] = useState<'strict' | 'normal' | 'relaxed'>('normal');
  const [historyFilter, setHistoryFilter] = useState<'all' | 'upload' | 'download' | 'live'>('all');
  const [expandedProofId, setExpandedProofId] = useState<string | null>(null);
  const [proofPage, setProofPage] = useState(0);
  const [gd, setDriveState] = useState<GDriveStateView | null>(null);
  const stateRevision = useRef<number | undefined>(undefined);
  const setGd = useCallback((next: GDriveStateView) => {
    if ((next.revision ?? 0) < (stateRevision.current ?? 0)) return;
    stateRevision.current = next.revision;
    setDriveState((previous) => {
      if (!previous || !next.delta) return next;
      if (!next.transfers.length && !next.delta.removed.length) {
        return { ...next, transfers: previous.transfers };
      }
      const changed = new Map(next.transfers.map((t) => [t.id, t]));
      const removed = new Set(next.delta.removed);
      const retained = previous.transfers.filter((t) => !removed.has(t.id)).map((t) => {
        const current = changed.get(t.id);
        changed.delete(t.id);
        return current ?? t;
      });
      return { ...next, transfers: [...changed.values()].concat(retained) };
    });
  }, []);
  const [crumbs, setCrumbs] = useState<Crumb[]>([{ id: 'root', name: 'My Drive' }]);
  const [files, setFiles] = useState<GDriveFileView[]>([]);
  const [selectedItemId, setSelectedItemId] = useState<string | null>(null);
  const [driveViewMode, setDriveViewMode] = useState<'grid' | 'list'>(() => {
    try {
      return localStorage.getItem('md.gdrive.view') === 'list' ? 'list' : 'grid';
    } catch {
      return 'grid';
    }
  });
  const [loading, setLoading] = useState(false);
  const [search, setSearch] = useState('');
  const [deleteAfter, setDeleteAfter] = useState(false);
  const [newFolderOpen, setNewFolderOpen] = useState(false);
  const [newFolderName, setNewFolderName] = useState('');
  const [verifying, setVerifying] = useState(false);
  const [verifyReport, setVerifyReport] = useState<GDriveVerifyReportView | null>(null);

  const [clientId, setClientId] = useState('');
  const [clientSecret, setClientSecret] = useState('');
  const [savingTransferSetting, setSavingTransferSetting] = useState(false);
  const [wifiOnly, setWifiOnly] = useState(true);
  const [mountPath, setMountPath] = useState('');
  const [rcloneRemote, setRcloneRemote] = useState('gdrive:');
  const [androidToken, setAndroidToken] = useState(() => localStorage.getItem(ANDROID_TOKEN_KEY) ?? '');
  const [androidOwnId, setAndroidOwnId] = useState('');
  const [getAccess, setGetAccess] = useState(false);
  const closeGetAccess = useCallback(() => setGetAccess(false), []);
  const [androidAccess, setAndroidAccess] = useState<GDriveAccessView | null>(null);
  const [androidJobs, setAndroidJobs] = useState<AndroidDriveJob[]>([]);
  const [androidListErr, setAndroidListErr] = useState('');
  const androidBridge = !desktopApi ? (window.meshdrop as AndroidDriveBridge) : null;

  useEffect(() => {
    if (!androidBridge) return;
    const at = localStorage.getItem(ANDROID_TOKEN_KEY)?.trim() ?? '';
    const rt = localStorage.getItem(ANDROID_REFRESH_KEY)?.trim() ?? '';
    if (at || rt) void androidBridge.gdriveAndroidSetToken?.(at, rt).catch(() => {});
    void androidBridge.gdriveAndroidOwnKeys?.().then(setAndroidOwnId, () => {});
    const poll = () => void androidBridge.gdriveAndroidTransfers?.().then(setAndroidJobs, () => {});
    poll();
    const id = setInterval(poll, 1500);
    return () => clearInterval(id);
  }, [androidToken]);

  const currentFolder = crumbs[crumbs.length - 1]!;
  const selectedItem = selectedItemId ? files.find((f) => f.id === selectedItemId) ?? null : null;

  useEffect(() => {
    setSelectedItemId(null);
  }, [currentFolder.id]);

  const setViewMode = (mode: 'grid' | 'list') => {
    setDriveViewMode(mode);
    try {
      localStorage.setItem('md.gdrive.view', mode);
    } catch {
      /* ignore */
    }
  };

  const openFolder = (f: GDriveFileView) => {
    if (!f.isFolder) return;
    setSelectedItemId(null);
    setSearch('');
    setCrumbs([...crumbs, { id: f.id, name: f.name }]);
  };

  const refreshState = useCallback(async () => {
    if (!desktopApi?.gdriveState) return;
    const s = await desktopApi.gdriveState();
    setGd(s);
    setClientId((prev) => prev || s.config.clientId);
    setWifiOnly(s.config.wifiOnly !== false);
    setMountPath((prev) => prev || s.config.mountPath);
    setRcloneRemote((prev) => prev || s.config.rcloneRemote);
  }, [desktopApi, setGd]);

  const saveTransferSetting = (
    field: 'smallConcurrency' | 'largeConcurrency' | 'chunkSizeMb',
    value: number,
  ) => {
    if (!desktopApi?.gdriveSaveConfig || savingTransferSetting) return;
    setSavingTransferSetting(true);
    void run(async () => {
      try {
        const updated = await desktopApi.gdriveSaveConfig!({ [field]: value }, 'summary');
        setDriveState((current) => current && { ...current, config: updated.config, running: updated.running });
        return 'Transfer setting applied';
      } finally {
        setSavingTransferSetting(false);
      }
    });
  };

  const loadFiles = useCallback(
    async (folderId = currentFolder.id, q = search) => {
      setLoading(true);
      setAndroidListErr('');
      try {
        if (desktopApi?.gdriveList) {
          setFiles(await desktopApi.gdriveList(folderId, q));
        } else if (androidToken.trim()) {
          const bridge = window.meshdrop as AndroidDriveBridge;
          const rt = localStorage.getItem(ANDROID_REFRESH_KEY)?.trim() ?? '';
          if (bridge.gdriveAndroidList) {
            await bridge.gdriveAndroidSetToken?.(androidToken.trim(), rt).catch(() => {});
            try {
              const items = await bridge.gdriveAndroidList(folderId, q);
              setFiles(Array.isArray(items) ? items : []);
              return;
            } catch (e) {
              const msg = e instanceof Error ? e.message : String(e);
              setAndroidListErr(msg);
              throw e;
            }
          }
          try {
            setFiles(await directList(androidToken.trim(), folderId, q));
          } catch (e) {
            const msg = e instanceof Error ? e.message : String(e);
            if (msg.includes('401') && rt && bridge.gdriveAndroidRefresh) {
              const refreshed = await bridge.gdriveAndroidRefresh(rt);
              if (refreshed?.accessToken && refreshed.accessToken !== androidToken.trim()) {
                localStorage.setItem(ANDROID_TOKEN_KEY, refreshed.accessToken);
                setAndroidToken(refreshed.accessToken);
                setFiles(await directList(refreshed.accessToken, folderId, q));
                return;
              }
            }
            setAndroidListErr(msg);
            throw e;
          }
        }
      } finally {
        setLoading(false);
      }
    },
    [desktopApi, currentFolder.id, search, androidToken],
  );

  useEffect(() => {
    void refreshState();
  }, [refreshState]);

  /** Signs the phone in; false: Google gave no sign-in. */
  const androidSignIn = async (full: boolean): Promise<boolean> => {
    const res = await (window.meshdrop as AndroidDriveBridge).gdriveAndroidAuth?.(full);
    if (!res?.accessToken) return false;
    localStorage.setItem(ANDROID_TOKEN_KEY, res.accessToken);
    if (res.refreshToken) localStorage.setItem(ANDROID_REFRESH_KEY, res.refreshToken);
    const allowed = res.fullAccess ?? full;
    localStorage.setItem(ANDROID_FULL_KEY, allowed ? 'yes' : 'no');
    setAndroidFull(allowed);
    setAndroidToken(res.accessToken);
    return true;
  };
  /** A folder in use is not visible with the small access: Drive answers 404 for it. */
  const hidden = (e?: string) => /\b404\b|not found/i.test(e ?? '');
  const accessTrouble = !(desktopApi ? gd?.fullAccess !== false : androidFull) && (desktopApi
    ? Boolean(gd?.liveRules.some((r) => hidden(r.lastStatus)) || gd?.transfers.some((x) => x.status === 'failed' && hidden(x.message)))
    : androidJobs.some((j) => j.status === 'failed' && hidden(j.error)));
  const fullAccess = desktopApi ? gd?.fullAccess !== false : androidFull;
  const ownId = desktopApi ? gd?.config.ownClientId ?? '' : androidOwnId;
  const saveOwnKeys = async (id: string, secret: string) => {
    if (desktopApi) setGd(await desktopApi.gdriveSetOwnKeys!(id, secret));
    else setAndroidOwnId((await androidBridge!.gdriveAndroidSetOwnKeys!(id, secret)) ?? '');
  };
  const signInOwn = async () => {
    if (desktopApi) setGd(await desktopApi.gdriveAuthStart!());
    else if (!(await androidSignIn(true))) return;
    setCrumbs([{ id: 'root', name: 'My Drive' }]);
    return 'Signed in with your own Google keys';
  };
  const hadFull = !desktopApi && localStorage.getItem(ANDROID_HAD_FULL_KEY) === 'yes';
  const access = desktopApi ? gd?.access : androidAccess ?? (hadFull ? { state: 'accepted' as const, asked: 0 } : undefined);
  const checkAccess = useCallback(async () => {
    if (desktopApi) {
      if (desktopApi.gdriveCheckAccess) setGd(await desktopApi.gdriveCheckAccess());
    } else {
      setAndroidAccess((await (window.meshdrop as AndroidDriveBridge).gdriveAndroidCheckAccess?.()) ?? null);
    }
  }, [desktopApi, setGd]);
  // opening Setup shows an answer that came meanwhile
  const asksAgain = subTab === 'setup' && !fullAccess && !ownId && (!desktopApi || access?.state === 'waiting');
  useEffect(() => {
    if (asksAgain) void checkAccess().catch(() => {});
  }, [asksAgain, checkAccess]);
  const signedIn = desktopApi ? Boolean(gd?.authenticated) : Boolean(androidToken.trim());
  const canUseKeys = desktopApi ? desktopApi.gdriveSetOwnKeys : androidBridge?.gdriveAndroidSetOwnKeys;
  const canAsk = desktopApi ? desktopApi.gdriveRequestAccess : androidBridge?.gdriveAndroidRequestAccess;
  const driveAccess = (
    <DriveAccess
      full={fullAccess}
      own={Boolean(ownId)}
      access={access}
      signedIn={signedIn}
      onChange={() => setAccessTo(!fullAccess)}
      onGet={canAsk || canUseKeys ? () => setGetAccess(true) : undefined}
      onCheck={() => void run(checkAccess)}
    />
  );
  const getAccessDialog = getAccess && (
    <GetAccessDialog
      access={access}
      email={gd?.accountEmail}
      needsSignIn={Boolean(desktopApi) && !signedIn}
      onAsk={canAsk && ((email, note) => void run(async () => {
        if (desktopApi) setGd(await desktopApi.gdriveRequestAccess!(note));
        else setAndroidAccess((await androidBridge!.gdriveAndroidRequestAccess!(email, note)) ?? null);
        return 'Your request is sent';
      }))}
      onSaveKeys={canUseKeys && ((id, secret) => void run(async () => {
        await saveOwnKeys(id, secret);
        setGetAccess(false); // the secret does not stay in the form, also when the sign-in after it is cancelled
        return signInOwn();
      }))}
      onCancel={closeGetAccess}
    />
  );
  const ownKeys = ownId ? (
    <OwnKeys
      saved={ownId}
      onSignIn={() => void run(signInOwn)}
      onRemove={() => void run(() => saveOwnKeys('', ''), 'Your keys are removed')}
    />
  ) : null;
  /** Signs the same account in again with the other access. */
  const changeAccess = (full: boolean) => {
    setAccessTo(null);
    void run(async () => {
      let allowed = full;
      if (desktopApi) {
        const s = await desktopApi.gdriveAuthStart!(full, gd?.accountEmail);
        setGd(s);
        allowed = s.fullAccess;
      } else {
        if (!(await androidSignIn(full))) return;
        if (!full && !ownId) localStorage.setItem(ANDROID_HAD_FULL_KEY, 'yes');
        allowed = localStorage.getItem(ANDROID_FULL_KEY) !== 'no';
      }
      setCrumbs([{ id: 'root', name: 'My Drive' }]);
      if (allowed !== full) return 'Google did not give full access. Nothing else changed.';
      return full ? 'Full Drive access is on' : 'Full Drive access is off';
    });
  };


  useEffect(() => {
    if (signedIn) void loadFiles(currentFolder.id, search);
  }, [signedIn, currentFolder.id, loadFiles]);

  const transferActive = gd?.transfers.some((t) => t.status === 'active') ?? false;
  useEffect(() => {
    if (!desktopApi?.gdriveState) return;
    const delay = transferActive || subTab === 'uploads' || subTab === 'downloads' || subTab === 'live' ? 1500 : 5000;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      try {
        const next = await desktopApi.gdriveState!(stateRevision.current);
        if (!stopped) setGd(next);
      } catch {
        // Retry on the next refresh.
      } finally {
        if (!stopped) timer = setTimeout(() => void poll(), delay);
      }
    };
    timer = setTimeout(() => void poll(), delay);
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [desktopApi, setGd, subTab, transferActive]);

  const runVerifyFolder = useCallback(
    (localDir: string, driveFolderId: string, driveFolderName: string) => {
      if (!desktopApi?.gdriveVerifyFolder) return;
      setVerifying(true);
      setVerifyReport(null);
      void run(async () => {
        try {
          const rep = await desktopApi.gdriveVerifyFolder!(localDir, driveFolderId, driveFolderName);
          setVerifyReport(rep);
          return rep.safeToDelete
            ? `100% Verified (${rep.verifiedFiles}/${rep.totalLocalFiles} files match by ${rep.algorithm})`
            : `Audit found ${rep.missing.length} missing & ${rep.mismatched.length} mismatched file(s)`;
        } finally {
          setVerifying(false);
        }
      });
    },
    [desktopApi, run],
  );

  const { uploads, liveSyncTransfers, downloads } = useMemo(() => {
    const all = gd?.transfers ?? [];
    const up: GDriveTransferView[] = [];
    const live: GDriveTransferView[] = [];
    const dl: GDriveTransferView[] = [];
    for (const t of all) {
      if (t.direction === 'download') dl.push(t);
      else if (t.batchId.startsWith('live:')) live.push(t);
      else up.push(t);
    }
    return { uploads: up, liveSyncTransfers: live, downloads: dl };
  }, [gd?.transfers]);
  const usagePct = gd && gd.quotaLimitBytes > 0 ? Math.min(100, (gd.quotaUsageBytes / gd.quotaLimitBytes) * 100) : 0;

  // Build compact History log (1 entry per 100%-completed folder/batch across Uploads, Downloads & Live Sync)
  const finishedBatches = useMemo(() => {
    const map = new Map<
      string,
      {
        id: string;
        name: string;
        kind: 'upload' | 'download' | 'live';
        direction: 'upload' | 'download';
        items: GDriveTransferView[];
        updatedAt: number;
      }
    >();
    for (const t of gd?.transfers ?? []) {
      const key = t.batchId || t.id;
      const kind: 'upload' | 'download' | 'live' =
        t.direction === 'download' ? 'download' : key.startsWith('live:') ? 'live' : 'upload';
      let e = map.get(key);
      if (!e) {
        e = { id: key, name: t.batchName || t.fileName, kind, direction: t.direction, items: [], updatedAt: t.updatedAt };
        map.set(key, e);
      }
      e.items.push(t);
      if (t.updatedAt > e.updatedAt) e.updatedAt = t.updatedAt;
    }
    return Array.from(map.values())
      .filter((e) => e.items.length > 0 && e.items.every((x) => x.status === 'completed'))
      .sort((a, b) => b.updatedAt - a.updatedAt);
  }, [gd?.transfers]);
  const cancelRemaining = (batchId: string, name: string) => {
    if (!desktopApi?.gdriveCancelBatch || !window.confirm(`Cancel the remaining uploads for “${name}”? Completed files will be kept.`)) return;
    void run(async () => setGd(await desktopApi.gdriveCancelBatch!(batchId)), 'Remaining upload canceled.');
  };
  const removeUpload = (batchId: string, name: string) => {
    if (!desktopApi?.gdriveRemoveUploadBatch) return;
    void run(async () => {
      const next = await desktopApi.gdriveRemoveUploadBatch!(batchId, name);
      if (!next) return;
      setGd(next);
      return 'Upload removed.';
    });
  };
  const cancelledFolders = new Set(gd?.cancelledFolderBatches ?? []);
  const pendingFolders = gd?.folderUploads ?? [];
  const pendingIds = new Set(pendingFolders.map((item) => item.batchId));
  const incompleteUploads = finishedBatches.filter((batch) => batch.kind === 'upload'
    && batch.items.some((t) => (t.batchExpectedFiles ?? 0) > batch.items.length));
  const incompleteIds = new Set(incompleteUploads.map((item) => item.id));
  const [uploadSourceWarnings, setUploadSourceWarnings] = useState<Record<string, string>>({});
  const sourceCheckKey = subTab === 'uploads' ? JSON.stringify([...new Set([
    ...pendingFolders.map((item) => item.batchId),
    ...incompleteUploads.filter((item) => item.items.some((t) => t.batchRootLocal)).map((item) => item.id),
  ])].slice(0, 1000)) : '[]';
  useEffect(() => {
    if (!desktopApi?.gdriveCheckUploadSources) return;
    const ids = JSON.parse(sourceCheckKey) as string[];
    if (!ids.length) return;
    let stopped = false;
    let running = false;
    const check = async () => {
      if (running) return;
      running = true;
      try {
        const warnings = await desktopApi.gdriveCheckUploadSources!(ids);
        if (!stopped) setUploadSourceWarnings(warnings);
      } catch {
        // The next refresh will check again.
      } finally {
        running = false;
      }
    };
    void check();
    const timer = window.setInterval(() => void check(), 10_000);
    return () => {
      stopped = true;
      window.clearInterval(timer);
    };
  }, [desktopApi, sourceCheckKey]);
  const historyEntries = finishedBatches.filter((item) => !incompleteIds.has(item.id) && !pendingIds.has(item.id));
  const androidUploads = androidJobs.filter((j) => j.direction === 'upload');
  const androidDownloads = androidJobs.filter((j) => j.direction === 'download');
  const activeUploadCount = desktopApi
    ? uploads.filter((t) => t.status !== 'completed').length + incompleteUploads.filter((b) => !pendingIds.has(b.id) && !cancelledFolders.has(b.id)).length + pendingFolders.length
    : androidUploads.filter((j) => j.status !== 'completed').length;
  const activeDownloadCount = desktopApi
    ? downloads.filter((t) => t.status !== 'completed').length
    : androidDownloads.filter((j) => j.status !== 'completed').length;

  return (
    <section className="gd-compact">
      {getAccessDialog}
      {accessTo !== null && <AccessDialog own={Boolean(ownId)} full={accessTo} onCancel={() => setAccessTo(null)} onConfirm={() => changeAccess(accessTo)} />}
      {/* Compact Account & Storage Quota Strip */}
      {gd?.authenticated && (
        <div className="gd-top-meta">
          {desktopApi?.gdriveSwitchAccount && (
            <div className="gd-acct-pills">
              {(gd.accounts ?? []).map((acc) => (
                <button
                  key={acc.email}
                  type="button"
                  className={`gd-meta-pill${acc.active ? ' active' : ''}`}
                  onClick={() => {
                    if (acc.active) return;
                    void run(async () => {
                      const s = await desktopApi.gdriveSwitchAccount!(acc.email);
                      setGd(s);
                      setCrumbs([{ id: 'root', name: 'My Drive' }]);
                      return `Switched to ${acc.email}`;
                    });
                  }}
                  title={acc.active ? 'Active Google Drive account' : `Switch to ${acc.email}`}
                >
                  {acc.email}
                </button>
              ))}
              <button
                type="button"
                className="gd-meta-pill add"
                onClick={() => void run(async () => {
                  const s = await desktopApi.gdriveAuthStart!();
                  setGd(s);
                  return 'Signed in with Google account';
                })}
                title="Add another Google Drive account"
              >
                + Add
              </button>
            </div>
          )}
          <div className="gd-quota-pill" title={gd.totalFreedBytes > 0 ? `Freed ${fmtBytes(gd.totalFreedBytes)} locally` : undefined}>
            <span className="gd-quota-text">
              {fmtBytes(gd.quotaUsageBytes)} / {fmtBytes(gd.quotaLimitBytes)} ({usagePct.toFixed(1)}%)
            </span>
            <span className="gd-quota-track">
              <span className="gd-quota-fill" style={{ width: `${Math.min(100, Math.max(4, usagePct))}%` }} />
            </span>
          </div>
        </div>
      )}

      {/* Single-Row Unified Drive Hero & Stat-Tab Bar */}
      <div className="gd-hero-bar">
        <button
          type="button"
          className={`gd-hero-drive${subTab === 'browse' ? ' active' : ''}`}
          onClick={() => setSubTab('browse')}
        >
          <span className="gd-hero-cloud" aria-hidden="true">
            <svg viewBox="0 0 60 46" width="54" height="42">
              <defs>
                <linearGradient id="gdCloudGrad" x1="0%" y1="0%" x2="100%" y2="100%">
                  <stop offset="0%" stopColor="#38bdf8" />
                  <stop offset="100%" stopColor="#2563eb" />
                </linearGradient>
              </defs>
              <path
                d="M16 40h29a11 11 0 0 0 2.2-21.78A15.5 15.5 0 0 0 17.5 12.8 11.5 11.5 0 0 0 16 40z"
                fill="url(#gdCloudGrad)"
              />
              <path
                d="M30 19l-7.5 7.5h4.8V36h5.4v-9.5h4.8L30 19z"
                fill="#fff"
              />
            </svg>
          </span>
          <span className="gd-hero-drive-text">
            <span className="gd-hero-drive-title">
              <strong>Drive</strong>
              <span className="gd-online-pill">
                <span className="gd-online-dot" aria-hidden="true" />
                Online
              </span>
            </span>
            <span className="gd-hero-drive-sub">High-speed upload, live sync &amp; Reefora Files</span>
          </span>
        </button>

        <span className="gd-hero-sep" aria-hidden="true" />

        <div className="gd-stat-pills">
          <button
            type="button"
            className={`gd-stat-pill${subTab === 'uploads' ? ' active' : ''}`}
            onClick={() => setSubTab('uploads')}
          >
            <span className="gd-stat-ico upload" aria-hidden="true">
              <svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" strokeLinejoin="round">
                <path d="M12 16V5" />
                <path d="M7.5 9.5L12 5l4.5 4.5" />
                <path d="M5 17.5v1a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2v-1" />
              </svg>
            </span>
            <span className="gd-stat-text">
              <strong>{activeUploadCount}</strong>
              <span>Uploads</span>
            </span>
          </button>

          <button
            type="button"
            className={`gd-stat-pill${subTab === 'downloads' ? ' active' : ''}`}
            onClick={() => setSubTab('downloads')}
          >
            <span className="gd-stat-ico download" aria-hidden="true">
              <svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" strokeLinejoin="round">
                <path d="M12 5v11" />
                <path d="M7.5 11.5L12 16l4.5-4.5" />
                <path d="M5 17.5v1a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2v-1" />
              </svg>
            </span>
            <span className="gd-stat-text">
              <strong>{activeDownloadCount}</strong>
              <span>Downloads</span>
            </span>
          </button>

          {Boolean(desktopApi) && (
            <button
              type="button"
              className={`gd-stat-pill${subTab === 'live' ? ' active' : ''}`}
              onClick={() => setSubTab('live')}
            >
              <span className="gd-stat-ico sync" aria-hidden="true">
                <svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" strokeLinejoin="round">
                  <path d="M17 2l4 4-4 4" />
                  <path d="M3 11v-1a4 4 0 0 1 4-4h14" />
                  <path d="M7 22l-4-4 4-4" />
                  <path d="M21 13v1a4 4 0 0 1-4 4H3" />
                </svg>
              </span>
              <span className="gd-stat-text">
                <strong>{gd?.liveRules.length ?? 0}</strong>
                <span>Live Sync</span>
              </span>
            </button>
          )}

          <button
            type="button"
            className={`gd-stat-pill${subTab === 'history' ? ' active' : ''}`}
            onClick={() => setSubTab('history')}
          >
            <span className="gd-stat-ico history" aria-hidden="true">
              <svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" strokeLinejoin="round">
                <circle cx="12" cy="12" r="9" />
                <path d="M12 7v5l3.5 2" />
              </svg>
            </span>
            <span className="gd-stat-text">
              <strong>{historyEntries.length}</strong>
              <span>History</span>
            </span>
          </button>
        </div>

        <span className="gd-hero-sep" aria-hidden="true" />

        <button
          type="button"
          className={`gd-stat-pill harbor${subTab === 'setup' ? ' active' : ''}`}
          onClick={() => setSubTab('setup')}
        >
          <span className="gd-stat-ico harbor" aria-hidden="true">
            <svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
              <path d="M5 14l2.4-7.2A2 2 0 0 1 9.3 5.5h5.4a2 2 0 0 1 1.9 1.3L19 14" />
              <rect x="4" y="14" width="16" height="5.5" rx="2" />
              <circle cx="16.5" cy="16.75" r="0.8" fill="currentColor" />
            </svg>
          </span>
          <span className="gd-stat-text">
            <strong>Reefora Files</strong>
            <span>Setup &amp; Mount</span>
          </span>
        </button>
      </div>

      {/* Verification status / verdict banner */}
      {verifying && (
        <div className="card" style={{ marginBottom: 12, borderColor: 'rgba(59,130,246,0.45)', background: 'rgba(59,130,246,0.06)' }}>
          <strong>🛡️ Verifying folder with SHA-256 checksums…</strong>
          <div className="muted" style={{ fontSize: 12, marginTop: 4 }}>
            Comparing every local file (including small files &amp; subfolders) against Google Drive by exact byte size and SHA-256 hash. Large folders can take a moment.
          </div>
        </div>
      )}

      {verifyReport && !verifying && (
        <div
          className="card"
          style={{
            marginBottom: 12,
            borderColor: verifyReport.safeToDelete ? 'rgba(16,185,129,0.55)' : 'rgba(239,68,68,0.55)',
            background: verifyReport.safeToDelete ? 'rgba(16,185,129,0.08)' : 'rgba(239,68,68,0.06)',
          }}
        >
          <div className="row space" style={{ flexWrap: 'wrap', gap: 8 }}>
            <div>
              <strong>
                {verifyReport.safeToDelete
                  ? `✅ 100% Verified (${verifyReport.algorithm}) — Safe to delete local copy`
                  : `⚠️ Incomplete / Mismatch — ${verifyReport.missing.length} missing, ${verifyReport.mismatched.length} mismatched`}
              </strong>
              <div className="muted" style={{ fontSize: 12, marginTop: 3 }}>
                Local: <code>{verifyReport.localDir}</code> → Drive: <strong>{verifyReport.driveFolderName}</strong>
              </div>
              <div className="muted" style={{ fontSize: 12, marginTop: 2 }}>
                <strong>{verifyReport.verifiedFiles} / {verifyReport.totalLocalFiles}</strong> files verified ({fmtBytes(verifyReport.verifiedBytes)} / {fmtBytes(verifyReport.totalLocalBytes)})
                {verifyReport.extraRemoteFiles > 0 ? ` · ${verifyReport.extraRemoteFiles} extra file(s) already on Drive` : ''}
              </div>
            </div>
            <div className="row" style={{ gap: 6, flexWrap: 'wrap' }}>
              {!verifyReport.safeToDelete && desktopApi?.gdriveUploadMissing && (verifyReport.missing.length + verifyReport.mismatched.length) > 0 && (
                <button
                  className="primary gdrive-btn-sm"
                  onClick={() =>
                    void run(async () => {
                      const rels = [...verifyReport.missing, ...verifyReport.mismatched].map((x) => x.relPath);
                      const res = await desktopApi.gdriveUploadMissing!(
                        verifyReport.localDir,
                        verifyReport.driveFolderId,
                        verifyReport.driveFolderName,
                        rels,
                      );
                      await refreshState();
                      setSelectedUploadBatch(res.batchId);
                      setSubTab('uploads');
                      return `Queued ${res.queued} missing/mismatched file(s) at High priority`;
                    })
                  }
                >
                  Upload {verifyReport.missing.length + verifyReport.mismatched.length} Missing / Mismatched
                </button>
              )}
              <button className="gdrive-btn-sm" onClick={() => setVerifyReport(null)}>Dismiss</button>
            </div>
          </div>
          {(verifyReport.missing.length > 0 || verifyReport.mismatched.length > 0) && (
            <ul className="list" style={{ marginTop: 8, maxHeight: 180, overflowY: 'auto', fontSize: 12 }}>
              {verifyReport.missing.map((m) => (
                <li key={`m:${m.relPath}`} className="row space" style={{ padding: '3px 0' }}>
                  <code>{m.relPath}</code>
                  <span style={{ color: '#dc2626', fontWeight: 600 }}>Missing on Drive ({fmtBytes(m.size)})</span>
                </li>
              ))}
              {verifyReport.mismatched.map((m) => (
                <li key={`x:${m.relPath}`} className="row space" style={{ padding: '3px 0' }}>
                  <code>{m.relPath}</code>
                  <span style={{ color: '#d97706', fontWeight: 600 }}>{m.reason || 'Checksum mismatch'}</span>
                </li>
              ))}
            </ul>
          )}
        </div>
      )}

      {subTab === 'browse' && (
        <>
          {!signedIn ? (
            <div className="card">
              <p>
                <strong>Sign in with Google</strong> to run parallel uploads &amp; downloads that survive restarts, live-sync folders, and mount Drive in
                Reefora Files.
              </p>
              <p className="muted">
                {ownId ? 'You use your own Google keys, with Full Drive access.' : 'Reefora Drop sees only the files it puts on your Drive.'}
              </p>
              <div className="row" style={{ gap: 8, flexWrap: 'wrap' }}>
                {desktopApi?.gdriveAuthStart ? (
                  <button
                    className="primary"
                    onClick={() =>
                      void run(async () => {
                        setGd(await desktopApi.gdriveAuthStart!());
                        return 'Signed in with Google';
                      })
                    }
                  >
                    Sign in with Google
                  </button>
                ) : (
                  <button
                    className="primary"
                    onClick={() =>
                      void run(async () => {
                        if (await androidSignIn(Boolean(ownId))) return 'Signed in with Google Drive';
                        setSubTab('setup');
                        return 'Sign in on the Setup tab';
                      })
                    }
                  >
                    Sign in with Google
                  </button>
                )}
                {desktopApi && <button onClick={() => void run(() => refreshState(), 'Refreshed')}>Refresh</button>}
                <button onClick={() => setSubTab('setup')}>{desktopApi ? 'Setup & Reefora Files' : 'Manual Token / Setup'}</button>
              </div>
            </div>
          ) : (
            <>
              {accessTrouble && (
                <div className="gd-access gd-access-note" role="note">
                  A folder in use here was not put on Drive by Reefora Drop, so Reefora Drop cannot see it.
                </div>
              )}
              <div className="gdrive-toolbar">
                <label className="gdrive-search-pill">
                  <svg viewBox="0 0 20 20" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true">
                    <circle cx="9" cy="9" r="6" />
                    <path d="M13.5 13.5L17.5 17.5" strokeLinecap="round" />
                  </svg>
                  <input
                    placeholder="Search Google Drive..."
                    value={search}
                    onChange={(e) => setSearch(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') void run(() => loadFiles(currentFolder.id, search));
                    }}
                  />
                </label>
                {desktopApi?.gdriveUploadFolder && (
                  <button
                    type="button"
                    className="primary gdrive-tool-pill"
                    title="Uploads a local folder and its subfolders into the open Drive folder"
                    onClick={() =>
                      void run(async () => {
                        const folder = await window.meshdrop.pickFolder();
                        if (!folder) return;
                        const destLabel = crumbs.map((c) => c.name).join(' / ');
                        const r = await desktopApi.gdriveUploadFolder!(folder, currentFolder.id, deleteAfter, destLabel);
                        if (!r.queued && !r.deferred) return;
                        await refreshState();
                        setSelectedUploadBatch(r.batchId);
                        setSubTab('uploads');
                        if (r.deferred) return 'Waiting for Drive. Reefora Drop will retry automatically.';
                        return `Started upload tab (${r.queued} files) into "${currentFolder.name}"`;
                      })
                    }
                  >
                    Upload Folder
                  </button>
                )}
                {desktopApi?.gdriveUploadFiles && (
                  <button
                    type="button"
                    className="gdrive-tool-pill"
                    title="Upload one or more files into the open Drive folder"
                    onClick={() =>
                      void run(async () => {
                        const picked = await window.meshdrop.pickFiles();
                        if (!picked.length) return;
                        const destLabel = crumbs.map((c) => c.name).join(' / ');
                        const result = await desktopApi.gdriveUploadFiles!(picked, currentFolder.id, deleteAfter, destLabel);
                        if (result.queued) {
                          await refreshState();
                          setSelectedUploadBatch(result.batchId);
                          setSubTab('uploads');
                        }
                        return formatDriveUploadResult(result, picked);
                      })
                    }
                  >
                    Upload File(s)
                  </button>
                )}
                {!desktopApi && androidBridge?.gdriveAndroidUpload && (
                  <button
                    type="button"
                    className="primary gdrive-tool-pill"
                    onClick={() =>
                      void run(async () => {
                        const picked = await window.meshdrop.pickFiles();
                        if (!picked.length) return;
                        const r = await androidBridge.gdriveAndroidUpload!(picked, currentFolder.id);
                        const list = await androidBridge.gdriveAndroidTransfers?.();
                        if (list) setAndroidJobs(list);
                        return `Started restart-safe upload (${r.queued} file(s)) into "${currentFolder.name}"`;
                      })
                    }
                  >
                    Upload into &ldquo;{currentFolder.name}&rdquo;
                  </button>
                )}
                {(desktopApi?.gdriveCreateFolder || androidBridge?.gdriveAndroidCreateFolder) && (
                  <button type="button" className="gdrive-tool-pill" onClick={() => setNewFolderOpen((v) => !v)}>
                    + New Folder
                  </button>
                )}
                <div className="gdrive-view-toggle" role="group" aria-label="View mode">
                  <button
                    type="button"
                    className={driveViewMode === 'grid' ? 'active' : ''}
                    onClick={() => setViewMode('grid')}
                    title="Grid view"
                    aria-label="Grid view"
                  >
                    <svg viewBox="0 0 20 20" width="16" height="16" fill="currentColor" aria-hidden="true">
                      <rect x="2.5" y="2.5" width="6.5" height="6.5" rx="1.6" />
                      <rect x="11" y="2.5" width="6.5" height="6.5" rx="1.6" />
                      <rect x="2.5" y="11" width="6.5" height="6.5" rx="1.6" />
                      <rect x="11" y="11" width="6.5" height="6.5" rx="1.6" />
                    </svg>
                  </button>
                  <button
                    type="button"
                    className={driveViewMode === 'list' ? 'active' : ''}
                    onClick={() => setViewMode('list')}
                    title="List view"
                    aria-label="List view"
                  >
                    <svg viewBox="0 0 20 20" width="16" height="16" fill="currentColor" aria-hidden="true">
                      <rect x="2.5" y="3.5" width="15" height="2.4" rx="1.2" />
                      <rect x="2.5" y="8.8" width="15" height="2.4" rx="1.2" />
                      <rect x="2.5" y="14.1" width="15" height="2.4" rx="1.2" />
                    </svg>
                  </button>
                </div>
                <button
                  type="button"
                  className="gdrive-refresh-btn"
                  title="Refresh folder"
                  aria-label="Refresh folder"
                  onClick={() => void run(() => loadFiles(currentFolder.id, search), 'Refreshed')}
                >
                  ↻
                </button>
              </div>

              {newFolderOpen && (desktopApi?.gdriveCreateFolder || androidBridge?.gdriveAndroidCreateFolder) && (
                <div className="card row" style={{ marginBottom: 10, gap: 8, flexWrap: 'wrap' }}>
                  <input
                    className="grow"
                    autoFocus
                    placeholder={`New folder name inside "${currentFolder.name}"...`}
                    value={newFolderName}
                    onChange={(e) => setNewFolderName(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' && newFolderName.trim()) {
                        const name = newFolderName.trim();
                        void run(async () => {
                          if (desktopApi?.gdriveCreateFolder) {
                            await desktopApi.gdriveCreateFolder(name, currentFolder.id);
                          } else if (androidBridge?.gdriveAndroidCreateFolder) {
                            await androidBridge.gdriveAndroidCreateFolder(name, currentFolder.id);
                          }
                          setNewFolderName('');
                          setNewFolderOpen(false);
                          await loadFiles();
                          return `Created folder "${name}"`;
                        });
                      }
                    }}
                  />
                  <button
                    className="primary"
                    disabled={!newFolderName.trim()}
                    onClick={() => {
                      const name = newFolderName.trim();
                      if (!name) return;
                      void run(async () => {
                        if (desktopApi?.gdriveCreateFolder) {
                          await desktopApi.gdriveCreateFolder(name, currentFolder.id);
                        } else if (androidBridge?.gdriveAndroidCreateFolder) {
                          await androidBridge.gdriveAndroidCreateFolder(name, currentFolder.id);
                        }
                        setNewFolderName('');
                        setNewFolderOpen(false);
                        await loadFiles();
                        return `Created folder "${name}"`;
                      });
                    }}
                  >
                    Create
                  </button>
                  <button onClick={() => setNewFolderOpen(false)}>Cancel</button>
                </div>
              )}

              {desktopApi && (
                <div className="row" style={{ marginBottom: 10, gap: 8, alignItems: 'center' }}>
                  <label className="toggle" style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                    <input type="checkbox" checked={deleteAfter} onChange={(e) => setDeleteAfter(e.target.checked)} />
                    <span>Delete local offline copies after SHA-256 verification (keep online-only on Drive)</span>
                  </label>
                  <HelpTip text="Off by default for safety. When enabled, Reefora Drop verifies every file's SHA-256 checksum against Google Drive BEFORE deleting the local copy, and saves a full verification receipt in History." />
                </div>
              )}

              <div className={`gdrive-sel-bar${selectedItem ? ' active' : ''}`}>
                <div className="gdrive-sel-left">
                  <span className={`gdrive-sel-check${selectedItem ? ' checked' : ''}`} aria-hidden="true">
                    {selectedItem ? '✓' : ''}
                  </span>
                  <span className="gdrive-sel-count">
                    {selectedItem
                      ? `1 ${selectedItem.isFolder ? 'folder' : 'file'} selected`
                      : 'Select a folder or file'}
                  </span>
                  <span className="gdrive-sel-divider" aria-hidden="true" />
                  <div className="gdrive-sel-actions">
                    {selectedItem?.isFolder && (
                      <button
                        type="button"
                        className="gdrive-sel-pill primary"
                        onClick={() => openFolder(selectedItem)}
                      >
                        Open
                      </button>
                    )}
                    {desktopApi?.gdriveVerifyFolder && (
                      <button
                        type="button"
                        className={`gdrive-sel-pill${!selectedItem || !selectedItem.isFolder ? ' muted-opt' : ''}`}
                        disabled={!selectedItem || !selectedItem.isFolder || verifying}
                        onClick={() => {
                          if (!selectedItem || !selectedItem.isFolder) return;
                          void run(async () => {
                            const localDir = await window.meshdrop.pickFolder();
                            if (!localDir) return;
                            runVerifyFolder(localDir, selectedItem.id, selectedItem.name);
                          });
                        }}
                        title={
                          selectedItem?.isFolder
                            ? `Verify a local folder against "${selectedItem.name}" on Drive using SHA-256`
                            : 'Select a folder to verify with SHA-256'
                        }
                      >
                        🛡️ Verify (SHA-256)
                      </button>
                    )}
                    {(desktopApi?.gdriveDownloadFolder ||
                      desktopApi?.gdriveDownloadFile ||
                      androidBridge?.gdriveAndroidDownloadFolder ||
                      androidBridge?.gdriveAndroidDownload) && (
                      <button
                        type="button"
                        className={`gdrive-sel-pill${!selectedItem ? ' muted-opt' : ''}`}
                        disabled={!selectedItem}
                        onClick={() => {
                          if (!selectedItem) return;
                          if (selectedItem.isFolder && desktopApi?.gdriveDownloadFolder) {
                            void run(async () => {
                              const dest = await window.meshdrop.pickFolder();
                              if (!dest) return;
                              const r = await desktopApi.gdriveDownloadFolder!(selectedItem.id, selectedItem.name, dest);
                              await refreshState();
                              setSelectedDownloadBatch(r.batchId);
                              setSubTab('downloads');
                              return `Started fast reboot-safe download (${r.queued} files) for "${selectedItem.name}"`;
                            });
                          } else if (selectedItem.isFolder && !desktopApi && androidBridge?.gdriveAndroidDownloadFolder) {
                            void run(async () => {
                              const r = await androidBridge.gdriveAndroidDownloadFolder!(selectedItem.id, selectedItem.name);
                              const list = await androidBridge.gdriveAndroidTransfers?.();
                              if (list) setAndroidJobs(list);
                              if (!r.queued) return `"${selectedItem.name}" has no downloadable files`;
                              setSubTab('downloads');
                              return `Downloading folder "${selectedItem.name}" (${r.queued} file(s)) to Download/MeshDrop/${selectedItem.name}`;
                            });
                          } else if (!selectedItem.isFolder && !desktopApi && androidBridge?.gdriveAndroidDownload) {
                            void run(async () => {
                              await androidBridge.gdriveAndroidDownload!(selectedItem.id, selectedItem.name, selectedItem.size);
                              const list = await androidBridge.gdriveAndroidTransfers?.();
                              if (list) setAndroidJobs(list);
                              return `Downloading "${selectedItem.name}" to Download/MeshDrop`;
                            });
                          } else if (!selectedItem.isFolder && desktopApi?.gdriveDownloadFile) {
                            void run(async () => {
                              const dest = await window.meshdrop.pickFolder();
                              const t = await desktopApi.gdriveDownloadFile!(selectedItem.id, selectedItem.name, selectedItem.size, dest || undefined);
                              await refreshState();
                              setSelectedDownloadBatch(t.batchId);
                              setSubTab('downloads');
                              return `Started fast reboot-safe download: ${selectedItem.name}`;
                            });
                          }
                        }}
                      >
                        ⬇ Download
                      </button>
                    )}
                    {desktopApi?.gdriveTrash && (
                      <button
                        type="button"
                        className={`gdrive-sel-pill${!selectedItem ? ' muted-opt' : ' trash-opt'}`}
                        disabled={!selectedItem}
                        onClick={() => {
                          if (!selectedItem) return;
                          if (!window.confirm(`Move "${selectedItem.name}" to Google Drive Trash?`)) return;
                          const target = selectedItem;
                          void run(async () => {
                            await desktopApi.gdriveTrash!(target.id);
                            setSelectedItemId(null);
                            await loadFiles();
                            return `Moved "${target.name}" to Trash`;
                          });
                        }}
                      >
                        🗑️ Trash
                      </button>
                    )}
                  </div>
                </div>
                <div className="gdrive-sel-right">
                  {selectedItem && (
                    <button
                      type="button"
                      className="gdrive-sel-clear"
                      onClick={() => setSelectedItemId(null)}
                      title="Clear selection"
                      aria-label="Clear selection"
                    >
                      ✕
                    </button>
                  )}
                </div>
              </div>

              {!desktopApi && androidListErr && (
                <div className="card row space" style={{ marginBottom: 12, gap: 8, borderColor: 'rgba(239,68,68,0.45)' }}>
                  <span style={{ fontSize: 13, color: '#ef4444' }}>Drive error: {androidListErr}</span>
                  <div className="row" style={{ gap: 6 }}>
                    <button onClick={() => void run(() => loadFiles(currentFolder.id, search))}>Retry</button>
                    <button
                      onClick={() =>
                        void run(async () => {
                          if (await androidSignIn(androidFull)) return 'Re-signed in to Google Drive';
                        })
                      }
                    >
                      Re-sign in
                    </button>
                  </div>
                </div>
              )}

              {!desktopApi && androidJobs.length > 0 && (
                <div className="card" style={{ marginBottom: 12 }}>
                  <div className="row space" style={{ marginBottom: 8 }}>
                    <strong>Uploads &amp; Downloads (restart-safe)</strong>
                    {androidJobs.some((j) => j.status === 'completed') && (
                      <button
                        onClick={() =>
                          void run(async () => {
                            await androidBridge?.gdriveAndroidClearDone?.();
                            const list = await androidBridge?.gdriveAndroidTransfers?.();
                            if (list) setAndroidJobs(list);
                          })
                        }
                      >
                        Clear done
                      </button>
                    )}
                  </div>
                  <ul className="list">
                    {androidJobs.map((j) => {
                      const pct = j.totalBytes > 0 ? Math.min(100, Math.round((j.doneBytes / j.totalBytes) * 100)) : j.status === 'completed' ? 100 : 0;
                      return (
                        <li key={j.id} style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                          <div className="row space" style={{ gap: 6 }}>
                            <span className="grow" style={{ fontWeight: 600, overflow: 'hidden', textOverflow: 'ellipsis' }}>
                              {j.direction === 'upload' ? '⬆ ' : '⬇ '}
                              {j.fileName}
                            </span>
                            <span className="muted" style={{ fontSize: 12 }}>
                              {j.status === 'completed'
                                ? j.verified
                                  ? `✓ ${(j.verifiedAlgo || 'SHA-256').toUpperCase()}${j.rustEngine ? ' · Rust' : ''}`
                                  : 'Done'
                                : j.status === 'failed'
                                  ? `Failed${j.error ? `: ${j.error}` : ''}`
                                  : `${pct}% · ${fmtBytes(j.doneBytes)}${j.totalBytes ? ` / ${fmtBytes(j.totalBytes)}` : ''}`}
                            </span>
                          </div>
                          <div style={{ height: 5, borderRadius: 99, background: 'color-mix(in srgb, var(--muted) 25%, transparent)', overflow: 'hidden' }}>
                            <div style={{ width: `${pct}%`, height: '100%', background: j.status === 'failed' ? '#ef4444' : j.status === 'completed' ? 'var(--ok)' : 'var(--accent)' }} />
                          </div>
                          <div className="row" style={{ gap: 6 }}>
                            {j.status === 'active' && (
                              <button onClick={() => void androidBridge?.gdriveAndroidPause?.(j.id).then(() => androidBridge?.gdriveAndroidTransfers?.().then(setAndroidJobs))}>
                                Pause
                              </button>
                            )}
                            {(j.status === 'paused' || j.status === 'failed') && (
                              <button className="primary" onClick={() => void androidBridge?.gdriveAndroidResume?.(j.id).then(() => androidBridge?.gdriveAndroidTransfers?.().then(setAndroidJobs))}>
                                Resume
                              </button>
                            )}
                            {j.status !== 'completed' && (
                              <button onClick={() => void androidBridge?.gdriveAndroidCancel?.(j.id).then(() => androidBridge?.gdriveAndroidTransfers?.().then(setAndroidJobs))}>
                                Cancel
                              </button>
                            )}
                          </div>
                        </li>
                      );
                    })}
                  </ul>
                </div>
              )}

              {loading ? (
                <p className="muted">Loading Google Drive folder…</p>
              ) : files.length === 0 ? (
                <p className="muted">This folder is empty.</p>
              ) : driveViewMode === 'grid' ? (
                <div
                  className="gdrive-grid"
                  onClick={(e) => {
                    if (e.target === e.currentTarget) setSelectedItemId(null);
                  }}
                >
                  {files.map((f) => {
                    const isSelected = selectedItemId === f.id;
                    return (
                      <button
                        key={f.id}
                        type="button"
                        className={`gdrive-tile${f.isFolder ? ' folder' : ' file'}${isSelected ? ' selected' : ''}`}
                        onClick={() => setSelectedItemId(isSelected ? null : f.id)}
                        onDoubleClick={() => openFolder(f)}
                        title={f.isFolder ? `${f.name} — Click to select, double-click to open` : `${f.name} (${fmtBytes(f.size)})`}
                      >
                        {isSelected && (
                          <span className="gdrive-tile-check" aria-hidden="true">
                            ✓
                          </span>
                        )}
                        <span className="gdrive-tile-ico" aria-hidden="true">
                          {f.isFolder ? (
                            <svg viewBox="0 0 52 44" width="50" height="42">
                              <path
                                className="gdrive-folder-back"
                                d="M4 9a5 5 0 0 1 5-5h11.2a4 4 0 0 1 2.83 1.17L26.2 8.4A2 2 0 0 0 27.6 9H43a5 5 0 0 1 5 5v21a5 5 0 0 1-5 5H9a5 5 0 0 1-5-5V9z"
                              />
                              <path
                                className="gdrive-folder-front"
                                d="M4 15h44v20a5 5 0 0 1-5 5H9a5 5 0 0 1-5-5V15z"
                              />
                            </svg>
                          ) : (
                            <svg viewBox="0 0 48 48" width="44" height="44">
                              <path
                                d="M12 5h16l10 10v26a4 4 0 0 1-4 4H12a4 4 0 0 1-4-4V9a4 4 0 0 1 4-4z"
                                fill="#dbeafe"
                                stroke="#60a5fa"
                                strokeWidth="2"
                              />
                              <path d="M28 5v10h10" fill="#93c5fd" />
                              <rect x="14" y="23" width="18" height="2.6" rx="1.3" fill="#3b82f6" />
                              <rect x="14" y="29" width="14" height="2.6" rx="1.3" fill="#60a5fa" />
                              <rect x="14" y="35" width="10" height="2.6" rx="1.3" fill="#93c5fd" />
                            </svg>
                          )}
                        </span>
                        <span className="gdrive-tile-text">
                          <span className="gdrive-tile-name">{f.name}</span>
                          <span className="gdrive-tile-meta">{f.isFolder ? 'Folder' : fmtBytes(f.size)}</span>
                        </span>
                      </button>
                    );
                  })}
                  {(desktopApi?.gdriveCreateFolder || androidBridge?.gdriveAndroidCreateFolder) && (
                    <button
                      type="button"
                      className="gdrive-tile gdrive-tile-new"
                      onClick={() => setNewFolderOpen(true)}
                    >
                      <span className="gdrive-tile-plus" aria-hidden="true">+</span>
                      <span className="gdrive-tile-name">New Folder</span>
                    </button>
                  )}
                </div>
              ) : (
                <ul className="gdrive-list">
                  {files.map((f) => {
                    const isSelected = selectedItemId === f.id;
                    return (
                      <li
                        key={f.id}
                        className={`gdrive-list-row${isSelected ? ' selected' : ''}`}
                        onClick={() => setSelectedItemId(isSelected ? null : f.id)}
                        onDoubleClick={() => openFolder(f)}
                      >
                        <span className="gdrive-list-ico" aria-hidden="true">
                          {f.isFolder ? (
                            <svg viewBox="0 0 52 44" width="32" height="28">
                              <path
                                className="gdrive-folder-back"
                                d="M4 9a5 5 0 0 1 5-5h11.2a4 4 0 0 1 2.83 1.17L26.2 8.4A2 2 0 0 0 27.6 9H43a5 5 0 0 1 5 5v21a5 5 0 0 1-5 5H9a5 5 0 0 1-5-5V9z"
                              />
                              <path className="gdrive-folder-front" d="M4 15h44v20a5 5 0 0 1-5 5H9a5 5 0 0 1-5-5V15z" />
                            </svg>
                          ) : (
                            <svg viewBox="0 0 48 48" width="28" height="28">
                              <path
                                d="M12 5h16l10 10v26a4 4 0 0 1-4 4H12a4 4 0 0 1-4-4V9a4 4 0 0 1 4-4z"
                                fill="#dbeafe"
                                stroke="#60a5fa"
                                strokeWidth="2"
                              />
                              <path d="M28 5v10h10" fill="#93c5fd" />
                            </svg>
                          )}
                        </span>
                        <span className="gdrive-list-name">{f.name}</span>
                        <span className="muted gdrive-list-meta">{f.isFolder ? 'Folder' : fmtBytes(f.size)}</span>
                      </li>
                    );
                  })}
                </ul>
              )}

              <div className="gdrive-footer">
                <div className="row" style={{ gap: 6, flexWrap: 'wrap', alignItems: 'center' }}>
                  <span className="muted" style={{ fontSize: 13 }}>Current folder:</span>
                  {crumbs.map((c, idx) => (
                    <span key={c.id} className="row" style={{ gap: 4, alignItems: 'center' }}>
                      {idx > 0 && <span className="muted">/</span>}
                      <button
                        type="button"
                        className={`gdrive-crumb-pill${idx === crumbs.length - 1 ? ' current' : ''}`}
                        onClick={() => setCrumbs(crumbs.slice(0, idx + 1))}
                      >
                        {c.name}
                      </button>
                    </span>
                  ))}
                  <HelpTip text="Click a folder or file to select it and enable Verify, Download, and Trash above. Double-click any folder to open it." />
                </div>
                <span className="muted" style={{ fontSize: 13 }}>
                  {files.length} items &nbsp;|&nbsp; Online-only{!desktopApi ? ' · Downloads → Download/MeshDrop' : ''}
                </span>
              </div>
            </>
          )}
        </>
      )}

      {subTab === 'uploads' &&
        (desktopApi ? (
          <>
            {pendingFolders.map((item) => (
              <div className="card row space" style={{ flexWrap: 'wrap', gap: 8 }} key={item.batchId}>
                <span><strong>{item.name}</strong>{' · '}
                  {uploadSourceWarnings[item.batchId]
                    ? <span role="status" style={{ color: 'var(--bad)' }}>{uploadSourceWarnings[item.batchId]}</span>
                    : item.error || (item.paused ? 'Paused' : 'Preparing uploads or waiting for Drive. Reefora Drop will retry automatically.')}
                </span>
                <div className="row" style={{ gap: 6 }}>
                  {(item.error || item.paused) && <button type="button" onClick={() => void run(async () => {
                    setGd(await desktopApi.gdriveResumeBatch!(item.batchId));
                  })}>Retry</button>}
                  <button className="danger" type="button" onClick={() => cancelRemaining(item.batchId, item.name)}>Cancel remaining</button>
                  <button className="danger" type="button" onClick={() => removeUpload(item.batchId, item.name)}>Remove</button>
                </div>
              </div>
            ))}
            {incompleteUploads.filter((item) => !pendingIds.has(item.id)).map((item) => {
              const total = item.items.reduce((max, t) => Math.max(max, t.batchExpectedFiles ?? 0), 0);
              const cancelled = cancelledFolders.has(item.id);
              const canContinue = item.items.some((t) => t.batchRootLocal && t.batchRootDriveId);
              return (
                <div className="card row space" style={{ flexWrap: 'wrap', gap: 8 }} key={item.id}>
                  <span><strong>{item.name}</strong>{' · '}{item.items.length.toLocaleString()} / {total.toLocaleString()} files uploaded
                    {cancelled && ' · Remaining upload canceled'}
                    {uploadSourceWarnings[item.id] && (
                      <span role="status" style={{ color: 'var(--bad)', display: 'block' }}>{uploadSourceWarnings[item.id]}</span>
                    )}
                  </span>
                  <div className="row" style={{ gap: 6, flexWrap: 'wrap' }}>
                    {!cancelled && <button className="danger" type="button" onClick={() => cancelRemaining(item.id, item.name)}>Cancel remaining</button>}
                    <button className="danger" type="button" onClick={() => removeUpload(item.id, item.name)}>Remove</button>
                    {canContinue && desktopApi.gdriveUploadRemaining && (
                      <button className={cancelled ? undefined : 'primary'} type="button" onClick={() => void run(async () => {
                        const result = await desktopApi.gdriveUploadRemaining!(item.id, item.name);
                        await refreshState();
                        if (!result.queued && !result.deferred) return;
                        setSelectedUploadBatch(result.batchId);
                        return result.deferred ? 'Waiting for Drive. Reefora Drop will retry automatically.' : `Queued ${result.queued.toLocaleString()} remaining files.`;
                      })}>Upload remaining</button>
                    )}
                  </div>
                </div>
              );
            })}
            <BatchQueueView
              direction="upload"
              items={uploads.filter((item) => !incompleteIds.has(item.batchId))}
              selectedBatch={selectedUploadBatch}
              onSelectBatch={setSelectedUploadBatch}
              onOpenHistory={() => setSubTab('history')}
              onVerifyBatch={runVerifyFolder}
              verifying={verifying}
              run={run}
              setGd={setGd}
            />
          </>
        ) : (
          <div className="card">
            <div className="row space" style={{ marginBottom: 8 }}>
              <strong>Phone Uploads → &ldquo;{currentFolder.name}&rdquo;</strong>
              <button
                className="primary"
                onClick={() =>
                  void run(async () => {
                    const picked = await window.meshdrop.pickFiles();
                    if (!picked.length) return;
                    const r = await androidBridge?.gdriveAndroidUpload?.(picked, currentFolder.id);
                    const list = await androidBridge?.gdriveAndroidTransfers?.();
                    if (list) setAndroidJobs(list);
                    return `Queued ${r?.queued ?? 0} file(s) into "${currentFolder.name}"`;
                  })
                }
              >
                + Upload into &ldquo;{currentFolder.name}&rdquo;
              </button>
            </div>
            {androidUploads.length === 0 ? (
              <p className="muted" style={{ margin: 0 }}>
                Open any folder in Online Drive, then tap Upload — progress survives phone restarts and verifies via Rust SHA-256.
              </p>
            ) : (
              <ul className="list">
                {androidUploads.map((j) => {
                  const pct = j.totalBytes > 0 ? Math.min(100, Math.round((j.doneBytes / j.totalBytes) * 100)) : j.status === 'completed' ? 100 : 0;
                  return (
                    <li key={j.id} className="row space" style={{ gap: 8 }}>
                      <span className="grow" style={{ fontWeight: 600 }}>⬆ {j.fileName}</span>
                      <span className="muted" style={{ fontSize: 12 }}>
                        {j.status === 'completed'
                          ? j.verified
                            ? `✓ ${(j.verifiedAlgo || 'SHA-256').toUpperCase()}${j.rustEngine ? ' · Rust' : ''}`
                            : 'Done'
                          : j.status === 'failed'
                            ? `Failed${j.error ? `: ${j.error}` : ''}`
                            : `${pct}% · ${fmtBytes(j.doneBytes)}`}
                      </span>
                      {j.status === 'active' && (
                        <button onClick={() => void androidBridge?.gdriveAndroidPause?.(j.id).then(() => androidBridge?.gdriveAndroidTransfers?.().then(setAndroidJobs))}>Pause</button>
                      )}
                      {(j.status === 'paused' || j.status === 'failed') && (
                        <button className="primary" onClick={() => void androidBridge?.gdriveAndroidResume?.(j.id).then(() => androidBridge?.gdriveAndroidTransfers?.().then(setAndroidJobs))}>Resume</button>
                      )}
                    </li>
                  );
                })}
              </ul>
            )}
          </div>
        ))}

      {subTab === 'downloads' &&
        (desktopApi ? (
          <BatchQueueView
            direction="download"
            items={downloads}
            selectedBatch={selectedDownloadBatch}
            onSelectBatch={setSelectedDownloadBatch}
            onOpenHistory={() => setSubTab('history')}
            run={run}
            setGd={setGd}
          />
        ) : (
          <div className="card">
            <div className="row space" style={{ marginBottom: 8 }}>
              <strong>Phone Downloads → Download/MeshDrop</strong>
              {androidDownloads.some((j) => j.status === 'completed') && (
                <button onClick={() => void androidBridge?.gdriveAndroidClearDone?.().then(() => androidBridge?.gdriveAndroidTransfers?.().then(setAndroidJobs))}>
                  Clear done
                </button>
              )}
            </div>
            {androidDownloads.length === 0 ? (
              <p className="muted" style={{ margin: 0 }}>
                Tap Download on any file in Online Drive to save it to Download/MeshDrop (restart-safe, verified by Rust SHA-256).
              </p>
            ) : (
              <ul className="list">
                {androidDownloads.map((j) => {
                  const pct = j.totalBytes > 0 ? Math.min(100, Math.round((j.doneBytes / j.totalBytes) * 100)) : j.status === 'completed' ? 100 : 0;
                  return (
                    <li key={j.id} className="row space" style={{ gap: 8 }}>
                      <span className="grow" style={{ fontWeight: 600 }}>⬇ {j.fileName}</span>
                      <span className="muted" style={{ fontSize: 12 }}>
                        {j.status === 'completed'
                          ? j.verified
                            ? `✓ ${(j.verifiedAlgo || 'SHA-256').toUpperCase()}${j.rustEngine ? ' · Rust' : ''}`
                            : 'Saved to Download/MeshDrop'
                          : j.status === 'failed'
                            ? `Failed${j.error ? `: ${j.error}` : ''}`
                            : `${pct}% · ${fmtBytes(j.doneBytes)}`}
                      </span>
                      {j.status === 'active' && (
                        <button onClick={() => void androidBridge?.gdriveAndroidPause?.(j.id).then(() => androidBridge?.gdriveAndroidTransfers?.().then(setAndroidJobs))}>Pause</button>
                      )}
                      {(j.status === 'paused' || j.status === 'failed') && (
                        <button className="primary" onClick={() => void androidBridge?.gdriveAndroidResume?.(j.id).then(() => androidBridge?.gdriveAndroidTransfers?.().then(setAndroidJobs))}>Resume</button>
                      )}
                    </li>
                  );
                })}
              </ul>
            )}
          </div>
        ))}

      {subTab === 'live' && desktopApi && (
        <div>
          <div className="row space" style={{ marginBottom: 10, gap: 8, flexWrap: 'wrap', alignItems: 'center' }}>
            <div className="row" style={{ gap: 8, alignItems: 'center' }}>
              <button
                className="primary"
                disabled={!signedIn}
                style={{ borderRadius: 999, padding: '7px 16px', fontWeight: 600 }}
                onClick={() => {
                  setLiveSyncOpen((prev) => {
                    if (prev) setLiveSyncSource(null);
                    return !prev;
                  });
                }}
              >
                {liveSyncOpen ? '× Close Live Sync Setup' : '+ Add Live Sync Folder'}
              </button>
              <HelpTip text="Watch local folders in real time and automatically sync changes to Google Drive (powered by Rust inotify + parallel scanning)." />
            </div>
            <span className="muted" style={{ fontSize: 12 }}>
              {gd?.liveRules.length ?? 0} active {(gd?.liveRules.length ?? 0) === 1 ? 'folder' : 'folders'}
            </span>
          </div>

          {liveSyncOpen && (
            <div
              className="card"
              style={{
                marginBottom: 14,
                padding: '14px 16px',
                borderRadius: 14,
                border: '1px solid rgba(59, 130, 246, 0.35)',
                background: 'rgba(59, 130, 246, 0.05)',
                display: 'flex',
                flexDirection: 'column',
                gap: 12,
              }}
            >
              {/* Section 1: Sync Mode */}
              <div>
                <div className="row" style={{ gap: 6, alignItems: 'center', marginBottom: 6 }}>
                  <strong style={{ fontSize: 12.5 }}>1. Sync Mode</strong>
                  <HelpTip text="Red (Mirror): deleting a local file moves it to Google Drive Trash and edits overwrite the file. Blue (Overwrite modified, keep deleted): edits replace the old file on Drive, but deleted local files stay on Drive. Green (Keep all): never deletes or overwrites—edits upload as numbered copies like file (2).ext." />
                </div>
                <div
                  role="radiogroup"
                  aria-label="Live Sync mode"
                  style={{
                    display: 'inline-flex',
                    gap: 6,
                    padding: 4,
                    borderRadius: 999,
                    background: 'rgba(148, 163, 184, 0.14)',
                    border: '1px solid rgba(148, 163, 184, 0.22)',
                    flexWrap: 'wrap',
                  }}
                >
                  {([
                    { id: 'mirror', label: 'Mirror (Trash deleted)', bg: '#dc2626', border: '#ef4444' },
                    { id: 'update-keep-deleted', label: 'Overwrite modified, keep deleted', bg: '#2563eb', border: '#3b82f6' },
                    { id: 'keep-all-numbered', label: 'Keep all (Numbered)', bg: '#16a34a', border: '#22c55e' },
                  ] as const).map((opt) => {
                    const active = liveSyncMode === opt.id;
                    return (
                      <button
                        key={opt.id}
                        type="button"
                        role="radio"
                        aria-checked={active}
                        onClick={() => setLiveSyncMode(opt.id)}
                        style={{
                          borderRadius: 999,
                          padding: '5px 12px',
                          fontSize: 12,
                          fontWeight: active ? 600 : 500,
                          background: active ? opt.bg : 'transparent',
                          color: active ? '#fff' : 'inherit',
                          border: `1px solid ${active ? opt.border : 'transparent'}`,
                          boxShadow: active ? `0 2px 10px ${opt.bg}55` : 'none',
                          transition: 'all 140ms ease',
                        }}
                      >
                        {opt.label}
                      </button>
                    );
                  })}
                </div>
              </div>

              {/* Section 2: Security / Deletion Protection Priority */}
              <div>
                <div className="row" style={{ gap: 6, alignItems: 'center', marginBottom: 6 }}>
                  <strong style={{ fontSize: 12.5 }}>2. Security Priority (Deletion Protection)</strong>
                  <HelpTip text="Controls when Mirror mode pauses and warns you before moving files to Google Drive Trash. High warns at 3+ deleted files, Normal at 10+ (or ≥50%), Low at 50+ (or ≥80%). Full-folder deletion or moves always trigger a warning." />
                </div>
                {liveSyncMode === 'mirror' ? (
                  <div
                    role="radiogroup"
                    aria-label="Deletion protection level"
                    style={{
                      display: 'inline-flex',
                      gap: 5,
                      padding: 3,
                      borderRadius: 999,
                      background: 'rgba(148, 163, 184, 0.14)',
                      border: '1px solid rgba(148, 163, 184, 0.22)',
                      alignItems: 'center',
                    }}
                  >
                    {([
                      { id: 'strict', label: 'High (3+ files)', bg: '#dc2626' },
                      { id: 'normal', label: 'Normal (10+ files)', bg: '#d97706' },
                      { id: 'relaxed', label: 'Low (50+ files)', bg: '#475569' },
                    ] as const).map((lvl) => {
                      const active = liveSyncProtection === lvl.id;
                      return (
                        <button
                          key={lvl.id}
                          type="button"
                          role="radio"
                          aria-checked={active}
                          onClick={() => setLiveSyncProtection(lvl.id)}
                          style={{
                            borderRadius: 999,
                            padding: '4px 11px',
                            fontSize: 11.5,
                            fontWeight: active ? 600 : 500,
                            background: active ? lvl.bg : 'transparent',
                            color: active ? '#fff' : 'inherit',
                            border: 'none',
                          }}
                        >
                          {lvl.label}
                        </button>
                      );
                    })}
                  </div>
                ) : (
                  <span className="muted" style={{ fontSize: 12 }}>
                    Files are never deleted from Google Drive in this mode (protection applies to Mirror mode).
                  </span>
                )}
              </div>

              {/* Section 3: Local Folder Selection */}
              <div>
                <div className="row" style={{ gap: 6, alignItems: 'center', marginBottom: 6 }}>
                  <strong style={{ fontSize: 12.5 }}>3. Local Folder to Sync</strong>
                  <HelpTip text="Pick the folder on your PC that Reefora Drop will watch in real time." />
                </div>
                <div className="row" style={{ gap: 8, flexWrap: 'wrap', alignItems: 'center' }}>
                  <button
                    type="button"
                    className={liveSyncSource ? '' : 'primary'}
                    style={{ borderRadius: 999, padding: '5px 14px', fontSize: 12 }}
                    onClick={() =>
                      void run(async () => {
                        const localPath = await window.meshdrop.pickFolder();
                        if (localPath) setLiveSyncSource(localPath);
                      })
                    }
                  >
                    {liveSyncSource ? 'Change Local Folder' : 'Choose Local Folder…'}
                  </button>
                  {liveSyncSource && (
                    <span
                      style={{
                        fontSize: 12,
                        padding: '4px 10px',
                        borderRadius: 999,
                        background: 'rgba(148, 163, 184, 0.16)',
                      }}
                    >
                      📁 {liveSyncSource}
                    </span>
                  )}
                </div>
              </div>

              {/* Section 4: Google Drive Destination */}
              <div>
                <div className="row" style={{ gap: 6, alignItems: 'center', marginBottom: 6 }}>
                  <strong style={{ fontSize: 12.5 }}>4. Where to Save on Google Drive</strong>
                  <HelpTip text="Choose an existing Google Drive folder or create a new one where your synced files will be saved." />
                </div>
                {liveSyncSource && desktopApi.gdriveList ? (
                  <DriveDestinationPicker
                    localPath={liveSyncSource}
                    listFiles={desktopApi.gdriveList}
                    createFolder={desktopApi.gdriveCreateFolder}
                    onCancel={() => {
                      setLiveSyncSource(null);
                      setLiveSyncOpen(false);
                    }}
                    onChoose={(destination) => {
                      const localPath = liveSyncSource;
                      const mode = liveSyncMode;
                      const protection = liveSyncProtection;
                      setLiveSyncSource(null);
                      setLiveSyncOpen(false);
                      void run(async () => {
                        const s = await desktopApi.gdriveLiveAdd!(localPath, destination.id, destination.name, deleteAfter, mode, protection);
                        setGd(s);
                        return s.liveRules.find((rule) => rule.localPath === localPath && rule.driveFolderId === destination.id)?.lastStatus;
                      });
                    }}
                  />
                ) : (
                  <span className="muted" style={{ fontSize: 12 }}>
                    Select a local folder in Step 3 first to pick your Google Drive destination.
                  </span>
                )}
              </div>
            </div>
          )}
          {!gd?.liveRules.length ? (
            <p className="muted">No live sync folders configured yet.</p>
          ) : (
            <ul className="list">
              {gd.liveRules.map((r) => (
                <li key={r.id} className="card" style={{ marginBottom: 8 }}>
                  <div className="row space">
                    <div>
                      <strong>{r.localPath}</strong>
                      <div className="row" style={{ gap: 6, flexWrap: 'wrap', alignItems: 'center', marginTop: 4 }}>
                        <span className="muted" style={{ fontSize: 12 }}>
                          → Google Drive: {r.driveFolderName}
                        </span>
                        <span
                          style={{
                            display: 'inline-block',
                            padding: '2px 9px',
                            borderRadius: 999,
                            fontSize: 11,
                            fontWeight: 600,
                            letterSpacing: 0.2,
                            color: '#fff',
                            background:
                              r.syncMode === 'mirror'
                                ? '#dc2626'
                                : r.syncMode === 'keep-all-numbered'
                                  ? '#16a34a'
                                  : '#2563eb',
                          }}
                        >
                          {r.syncMode === 'mirror'
                            ? 'Mirror (Trash deleted)'
                            : r.syncMode === 'keep-all-numbered'
                              ? 'Keep all (Numbered)'
                              : 'Overwrite modified, keep deleted'}
                        </span>
                        {r.syncMode === 'mirror' && desktopApi?.gdriveLiveSetProtection && (
                          <span style={{ display: 'inline-flex', gap: 3, alignItems: 'center', marginLeft: 4 }}>
                            {([
                              { id: 'strict', label: 'High', bg: '#dc2626' },
                              { id: 'normal', label: 'Normal', bg: '#d97706' },
                              { id: 'relaxed', label: 'Low', bg: '#475569' },
                            ] as const).map((lvl) => {
                              const active = (r.deleteProtection ?? 'normal') === lvl.id;
                              return (
                                <button
                                  key={lvl.id}
                                  type="button"
                                  title={`Deletion protection: ${lvl.label}`}
                                  onClick={() => void run(async () => {
                                    const s = await desktopApi.gdriveLiveSetProtection!(r.id, lvl.id);
                                    setGd(s);
                                    return `Protection set to ${lvl.label}.`;
                                  })}
                                  style={{
                                    borderRadius: 999,
                                    padding: '1px 7px',
                                    fontSize: 10,
                                    fontWeight: active ? 600 : 400,
                                    background: active ? lvl.bg : 'rgba(255,255,255,0.08)',
                                    color: active ? '#fff' : 'inherit',
                                    border: 'none',
                                  }}
                                >
                                  {lvl.label}
                                </button>
                              );
                            })}
                          </span>
                        )}
                        {r.deleteLocalAfter && (
                          <span className="muted" style={{ fontSize: 12 }}>· Auto-free local space</span>
                        )}
                      </div>
                      <div className="muted" style={{ fontSize: 12 }}>
                        {r.lastStatus ?? 'Watching'}
                        {r.lastSyncAt ? ` · ${fmtTime(r.lastSyncAt)}` : ''}
                      </div>
                    </div>
                    <div className="row" style={{ gap: 5, flexWrap: 'nowrap', flexShrink: 0 }}>
                      {desktopApi?.gdriveVerifyFolder && (
                        <button
                          className="gdrive-btn-sm"
                          disabled={verifying}
                          onClick={() => runVerifyFolder(r.localPath, r.driveFolderId, r.driveFolderName)}
                          title="Verify every local file against Google Drive using SHA-256 checksums"
                        >
                          {verifying ? 'Verifying…' : '🛡️ Verify'}
                        </button>
                      )}
                      <button className="gdrive-btn-sm" onClick={() => void run(async () => {
                        const s = await desktopApi.gdriveLiveSyncNow!(r.id);
                        setGd(s);
                        return s.liveRules.find((rule) => rule.id === r.id)?.lastStatus;
                      })}>Sync now</button>
                      <button className="danger gdrive-btn-sm" onClick={() => void run(async () => setGd(await desktopApi.gdriveLiveRemove!(r.id)), 'Stopped')}>
                        Remove
                      </button>
                    </div>
                  </div>
                  {r.pendingDelete && desktopApi?.gdriveLiveConfirmDelete && (
                    <div
                      style={{
                        marginTop: 10,
                        padding: '10px 12px',
                        borderRadius: 8,
                        border: '1px solid rgba(245, 158, 11, 0.5)',
                        background: 'rgba(245, 158, 11, 0.12)',
                      }}
                    >
                      <div style={{ fontWeight: 600, marginBottom: 4 }}>
                        ⚠️ Deletion Protection: {r.pendingDelete.count} of {r.pendingDelete.totalTracked} files removed locally
                      </div>
                      <div className="muted" style={{ fontSize: 12, marginBottom: 8 }}>
                        {r.pendingDelete.reason} Nothing has been deleted from Google Drive yet. Should Reefora Drop move these files to Google Drive Trash?
                      </div>
                      <div className="row" style={{ gap: 8, flexWrap: 'wrap' }}>
                        <button
                          style={{ background: '#16a34a', color: '#fff', borderColor: '#22c55e' }}
                          onClick={() => void run(async () => {
                            const s = await desktopApi.gdriveLiveConfirmDelete!(r.id, false);
                            setGd(s);
                            return s.liveRules.find((rule) => rule.id === r.id)?.lastStatus;
                          })}
                        >
                          Keep on Google Drive
                        </button>
                        {desktopApi?.gdriveLiveRelink && (
                          <button
                            style={{ background: '#2563eb', color: '#fff', borderColor: '#3b82f6' }}
                            onClick={() => void run(async () => {
                              const picked = await window.meshdrop.pickFolder();
                              if (!picked) return;
                              const s = await desktopApi.gdriveLiveRelink!(r.id, picked);
                              setGd(s);
                              return s.liveRules.find((rule) => rule.id === r.id)?.lastStatus;
                            })}
                          >
                            Re-link Moved Folder
                          </button>
                        )}
                        <button
                          style={{ background: '#dc2626', color: '#fff', borderColor: '#ef4444' }}
                          onClick={() => void run(async () => {
                            const s = await desktopApi.gdriveLiveConfirmDelete!(r.id, true);
                            setGd(s);
                            return s.liveRules.find((rule) => rule.id === r.id)?.lastStatus;
                          })}
                        >
                          Move {r.pendingDelete.count} {r.pendingDelete.count === 1 ? 'file' : 'files'} to Drive Trash
                        </button>
                      </div>
                    </div>
                  )}
                </li>
              ))}
            </ul>
          )}
          {liveSyncTransfers.length > 0 && (
            <div style={{ marginTop: 14 }}>
              <h4 style={{ margin: '0 0 8px' }}>Live Sync Activity</h4>
              <BatchQueueView
                direction="upload"
                labelOverride="Live Sync"
                items={liveSyncTransfers}
                selectedBatch={selectedSyncBatch}
                onSelectBatch={setSelectedSyncBatch}
                onOpenHistory={() => setSubTab('history')}
                onVerifyBatch={runVerifyFolder}
                verifying={verifying}
                run={run}
                setGd={setGd}
              />
            </div>
          )}
        </div>
      )}

      {subTab === 'history' && (
        <div>
          <div className="row space" style={{ marginBottom: 10, flexWrap: 'wrap', gap: 8 }}>
            <div className="row" style={{ gap: 6, flexWrap: 'wrap' }}>
              <button className={historyFilter === 'all' ? 'primary gdrive-btn-sm' : 'gdrive-btn-sm'} onClick={() => setHistoryFilter('all')}>
                All ({historyEntries.length})
              </button>
              <button className={historyFilter === 'upload' ? 'primary gdrive-btn-sm' : 'gdrive-btn-sm'} onClick={() => setHistoryFilter('upload')}>
                Uploads ({historyEntries.filter((e) => e.kind === 'upload').length})
              </button>
              <button className={historyFilter === 'download' ? 'primary gdrive-btn-sm' : 'gdrive-btn-sm'} onClick={() => setHistoryFilter('download')}>
                Downloads ({historyEntries.filter((e) => e.kind === 'download').length})
              </button>
              <button className={historyFilter === 'live' ? 'primary gdrive-btn-sm' : 'gdrive-btn-sm'} onClick={() => setHistoryFilter('live')}>
                Live Sync ({historyEntries.filter((e) => e.kind === 'live').length})
              </button>
            </div>
            {desktopApi?.gdriveClearCompleted && historyEntries.length > 0 && (
              <button
                className="gdrive-btn-sm"
                onClick={() =>
                  void run(
                    async () => setGd(await desktopApi.gdriveClearCompleted!()),
                    'Cleared transfer history (cloud and local files untouched)',
                  )
                }
                title="Removes entries from this history log only — never deletes any files from Google Drive or your PC"
              >
                Clear All History
              </button>
            )}
          </div>
          {(() => {
            const shown = historyFilter === 'all' ? historyEntries : historyEntries.filter((e) => e.kind === historyFilter);
            if (shown.length === 0) {
              return <p className="muted">No completed folders in history yet. Finished uploads, downloads, and live sync sessions appear here automatically.</p>;
            }
            return (
              <div className="gdrive-prio-list">
                {shown.map((e) => {
                  const totalBytes = e.items.reduce((s, x) => s + x.totalBytes, 0);
                  const verifiedCount = e.items.filter((x) => x.verified === 'sha256' || x.verified === 'md5').length;
                  const sha256Count = e.items.filter((x) => x.verified === 'sha256').length;
                  const deletedCount = e.items.filter((x) => x.deletedLocal).length;
                  const expectedTotal = e.items.reduce((m, x) => Math.max(m, x.batchExpectedFiles ?? 0), 0);
                  const allAccounted = expectedTotal === 0 || e.items.length >= expectedTotal;
                  const verifiedAll = e.items.length > 0 && verifiedCount === e.items.length && allAccounted;
                  const withRoot = e.items.find((x) => x.batchRootLocal && x.batchRootDriveId);
                  const kindTag = e.kind === 'upload' ? (allAccounted ? '↑ Uploaded' : '↑ Incomplete upload') : e.kind === 'download' ? '↓ Downloaded' : '↻ Live Sync';
                  const isOpen = expandedProofId === e.id;
                  return (
                    <div key={e.id} style={{ borderBottom: '1px solid var(--border)' }}>
                      <div className="row space" style={{ padding: '8px 12px', gap: 10, flexWrap: 'wrap', fontSize: 13 }}>
                        <span className="row" style={{ gap: 8, alignItems: 'center', minWidth: 0, flexWrap: 'wrap' }}>
                          <span style={{ color: '#059669', fontWeight: 700 }}>✓</span>
                          <strong>{e.name}</strong>
                          <span className="muted" style={{ fontSize: 12 }}>
                            {kindTag} · {e.items.length}{expectedTotal > 0 ? `/${expectedTotal}` : ''} file{e.items.length === 1 ? '' : 's'} · {fmtBytes(totalBytes)}
                            {e.updatedAt ? ` · ${fmtTime(e.updatedAt)}` : ''}
                          </span>
                          {verifiedAll ? (
                            <span
                              className="badge"
                              style={{ background: 'rgba(16,185,129,0.16)', color: '#059669', fontSize: 11, fontWeight: 700 }}
                              title="Every single file in this batch matched Google Drive by checksum (0 missing)"
                            >
                              ✓ 100% {sha256Count > 0 ? 'SHA-256' : 'MD5'} verified · 0 missing
                              {deletedCount > 0 ? ` · ${deletedCount} deleted after verify` : ''}
                            </span>
                          ) : verifiedCount > 0 ? (
                            <span
                              className="badge"
                              style={{ background: 'rgba(59,130,246,0.14)', color: '#2563eb', fontSize: 11, fontWeight: 700 }}
                            >
                              ✓ {verifiedCount}/{e.items.length} checksum verified
                              {deletedCount > 0 ? ` · ${deletedCount} deleted after verify` : ''}
                            </span>
                          ) : (
                            <span className="muted" style={{ fontSize: 11 }}>
                              (uploaded before SHA-256 receipts — click Verify)
                            </span>
                          )}
                        </span>
                        <div className="row" style={{ gap: 6 }}>
                          <button
                            type="button"
                            className="gdrive-btn-sm"
                            onClick={() => { setExpandedProofId(isOpen ? null : e.id); setProofPage(0); }}
                            title="Inspect per-file SHA-256 verification receipt"
                          >
                            {isOpen ? 'Hide Proof' : 'View Proof'}
                          </button>
                          {e.direction === 'upload' && withRoot?.batchRootLocal && withRoot.batchRootDriveId && (
                            <button
                              type="button"
                              className="gdrive-btn-sm"
                              disabled={verifying}
                              onClick={() => runVerifyFolder(withRoot.batchRootLocal!, withRoot.batchRootDriveId!, e.name)}
                            >
                              🛡️ Verify
                            </button>
                          )}
                          {desktopApi?.gdriveClearCompleted && (
                            <button
                              type="button"
                              className="gdrive-btn-sm"
                              onClick={() =>
                                void run(
                                  async () => setGd(await desktopApi.gdriveClearCompleted!(e.direction, e.id)),
                                  `Removed "${e.name}" from history`,
                                )
                              }
                              title="Removes from this history log only — never deletes files from Google Drive or your PC"
                            >
                              Remove
                            </button>
                          )}
                        </div>
                      </div>
                      {isOpen && (
                        <div style={{ padding: '6px 14px 10px', background: 'color-mix(in srgb, var(--bg, transparent) 45%, var(--panel))', fontSize: 12 }}>
                          <div className="muted" style={{ marginBottom: 6 }}>
                            Verification Receipt: <strong>{verifiedCount}/{e.items.length}</strong> files checksum-matched
                            {expectedTotal > 0 ? ` (expected ${expectedTotal} files, ${Math.max(0, expectedTotal - e.items.length)} missing)` : ''}
                            {deletedCount > 0 ? ` · ${deletedCount} local copy deleted ONLY after SHA-256 match` : ' · local copies kept'}.
                          </div>
                          <div style={{ maxHeight: 200, overflowY: 'auto', display: 'flex', flexDirection: 'column', gap: 3 }}>
                            {e.items.slice(proofPage * 100, (proofPage + 1) * 100).map((f) => (
                              <div key={f.id} className="row space" style={{ gap: 8, padding: '2px 0' }}>
                                <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                                  <strong>{f.fileName}</strong> <span className="muted">({fmtBytes(f.totalBytes)})</span>
                                </span>
                                <span className="muted" style={{ whiteSpace: 'nowrap', fontSize: 11.5 }}>
                                  {f.verified === 'sha256' ? (
                                    <span style={{ color: '#059669', fontWeight: 600 }} title={f.verifiedHash}>
                                      ✓ SHA-256 {f.verifiedHash ? `${f.verifiedHash.slice(0, 12)}…` : ''}
                                    </span>
                                  ) : f.verified === 'md5' ? (
                                    <span style={{ color: '#059669', fontWeight: 600 }} title={f.verifiedHash}>
                                      ✓ MD5 {f.verifiedHash ? `${f.verifiedHash.slice(0, 12)}…` : ''}
                                    </span>
                                  ) : (
                                    'No hash recorded'
                                  )}
                                  {f.deletedLocal ? ' · Deleted locally after match' : ''}
                                </span>
                              </div>
                            ))}
                          </div>
                          {e.items.length > 100 && (
                            <div className="row">
                              <button disabled={proofPage === 0} onClick={() => setProofPage(proofPage - 1)}>Previous receipts</button>
                              <span>{proofPage + 1} / {Math.ceil(e.items.length / 100)}</span>
                              <button disabled={(proofPage + 1) * 100 >= e.items.length} onClick={() => setProofPage(proofPage + 1)}>Next receipts</button>
                            </div>
                          )}
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            );
          })()}
        </div>
      )}

      {subTab === 'setup' && (
        <div className="card">
          {desktopApi ? (
            <>
              <h3 style={{ marginTop: 0 }}>Google Drive Account &amp; Parallel Engine</h3>
              <p className="muted">
                OAuth is pre-configured—just click <strong>Connect Google Drive</strong> to sign in with any Google account.
              </p>
              <div className="row" style={{ gap: 8, marginBottom: 14, flexWrap: 'wrap' }}>
                <button
                  className="primary"
                  onClick={() =>
                    void run(async () => {
                      setGd(await desktopApi.gdriveAuthStart!());
                      return 'Signed in with Google';
                    })
                  }
                >
                  Connect Google Drive
                </button>
                <button onClick={() => void run(() => refreshState(), 'Refreshed')}>Refresh</button>
              </div>

              {gd?.authenticated && (gd.accounts?.length ?? 0) > 0 && (
                <div className="gd-accounts">
                  <div className="gd-accounts-head">
                    <strong>Signed-in accounts</strong>
                    {(gd.accounts?.length ?? 0) > 1 && desktopApi.gdriveLogout && (
                      <button type="button" className="danger" onClick={() => setSignOut({ all: true })}>
                        Sign out of all
                      </button>
                    )}
                  </div>
                  {(gd.accounts ?? []).map((acc) => (
                    <div key={acc.email} className="gd-account-row">
                      <span className="gd-account-email">
                        {acc.email}
                        {acc.active && <span className="gd-account-badge">Active</span>}
                        {acc.fullAccess && <span className="gd-account-badge">Full access</span>}
                        {acc.ownKeys && <span className="gd-account-badge">Own keys</span>}
                      </span>
                      <span className="muted gd-account-quota">
                        {fmtBytes(acc.quotaUsageBytes)} of {fmtBytes(acc.quotaLimitBytes)}
                      </span>
                      <button
                        type="button"
                        className="danger"
                        onClick={() => setSignOut((gd.accounts?.length ?? 0) > 1 ? { email: acc.email } : { all: true, email: acc.email })}
                      >
                        Sign out
                      </button>
                    </div>
                  ))}
                </div>
              )}
              {driveAccess}
              {ownKeys}
              {signOut && (
                <SignOutDialog
                  target={signOut}
                  onCancel={() => setSignOut(null)}
                  onConfirm={() => {
                    const t = signOut;
                    setSignOut(null);
                    void run(async () => {
                      if (!t.all && t.email && desktopApi.gdriveRemoveAccount) {
                        setGd(await desktopApi.gdriveRemoveAccount(t.email));
                        setCrumbs([{ id: 'root', name: 'My Drive' }]);
                        return `Signed out of ${t.email}`;
                      }
                      setGd(await desktopApi.gdriveLogout!());
                      return 'Signed out of Google Drive';
                    });
                  }}
                />
              )}

              <div className="row" style={{ marginBottom: 10, gap: 10, flexWrap: 'wrap', alignItems: 'center' }}>
                {([
                  { field: 'smallConcurrency', label: 'Small workers', min: 1, max: 16, help: 'Maximum parallel uploads for files smaller than 5 MB.' },
                  { field: 'largeConcurrency', label: 'Large streams', min: 1, max: 8, help: 'Limits large uploads and downloads separately. When you lower the limit, transfers already running finish normally.' },
                  { field: 'chunkSizeMb', label: 'Chunk MB', min: 4, max: 64, help: 'Size of each chunk for large resumable uploads. Running uploads use the new size from their next chunk.' },
                ] as const).map(({ field, label, min, max, help }) => (
                  <div className="row" key={field} style={{ gap: 4 }}>
                    <label className="row" style={{ gap: 4 }}>
                      {label}
                      <select
                        value={gd?.config[field] ?? ''}
                        disabled={!gd || savingTransferSetting}
                        onChange={(e) => saveTransferSetting(field, Number(e.target.value))}
                      >
                        {!gd && <option value="">Loading…</option>}
                        {Array.from({ length: max - min + 1 }, (_, index) => {
                          const value = min + index;
                          return <option key={value} value={value}>{value}</option>;
                        })}
                      </select>
                    </label>
                    <HelpTip text={help} />
                  </div>
                ))}
                {gd?.running && (
                  <small className="muted" style={{ width: '100%' }}>
                    Running now · Small uploads {gd.running.smallUploads}/{gd.config.smallConcurrency}
                    {' · '}Large uploads {gd.running.largeUploads}/{gd.config.largeConcurrency}
                    {' · '}Downloads {gd.running.downloads}/{gd.config.largeConcurrency}
                  </small>
                )}
                <label className="row" style={{ gap: 6, width: '100%' }}>
                  <input type="checkbox" checked={wifiOnly} onChange={(e) => setWifiOnly(e.target.checked)} />
                  <span>Unmetered Wi-Fi only (pause on phone hotspots &amp; cellular)</span>
                  <HelpTip text="On by default. Automatically pauses Drive uploads when connected to a phone hotspot or metered cellular network. Uncheck if you want to upload using mobile data." />
                </label>
                <button
                  onClick={() =>
                    void run(async () => {
                      const s = await desktopApi.gdriveSaveConfig!({
                        clientId,
                        clientSecret: clientSecret || undefined,
                        wifiOnly,
                        mountPath,
                        rcloneRemote,
                      });
                      setClientSecret('');
                      setGd(s);
                      return 'Google Drive settings saved';
                    })
                  }
                >
                  Save Drive Settings
                </button>
              </div>

              <hr />
              <h3>
                Reefora Files Virtual Drive{' '}
                <HelpTip text="Lets Reefora Files (or any file manager) browse and open all 5 TB of your online Google Drive without storing offline copies on your SSD." />
              </h3>
              <p className="muted">
                <strong>Option 1 — Built-in WebDAV (works immediately):</strong> Open{' '}
                <code>{gd?.config.webdavUrl ?? 'dav://127.0.0.1:47295/webdav/'}</code> in Reefora Files (or click <em>Google Drive</em> in Reefora Files&apos; sidebar).
              </p>
              <div className="row" style={{ marginBottom: 10, gap: 8, flexWrap: 'wrap' }}>
                <button
                  onClick={() => {
                    void navigator.clipboard?.writeText(gd?.config.webdavUrl ?? 'dav://127.0.0.1:47295/webdav/');
                  }}
                >
                  Copy WebDAV URL
                </button>
                <button
                  className="danger"
                  onClick={() =>
                    void run(async () => {
                      setGd(await desktopApi.gdriveMountStop!());
                      return 'Unmounted Google Drive from Reefora Files';
                    })
                  }
                >
                  Unmount Drive
                </button>
                <HelpTip text="Cleanly unmounts Google Drive from Reefora Files (both WebDAV GVFS mount and rclone FUSE mount)." />
              </div>
              <p className="muted">
                <strong>Option 2 — Native FUSE Folder (rclone):</strong>{' '}
                {gd?.mount.rcloneInstalled ? 'rclone detected.' : 'Install rclone to mount as a native folder.'}
              </p>
              <div className="row" style={{ gap: 8, flexWrap: 'wrap' }}>
                <input value={rcloneRemote} onChange={(e) => setRcloneRemote(e.target.value)} style={{ width: 110 }} />
                <input className="grow" value={mountPath} onChange={(e) => setMountPath(e.target.value)} />
                <button onClick={() => void run(async () => setGd(await desktopApi.gdriveMountStart!()), 'Mounted for Reefora Files')}>
                  Mount for Reefora Files
                </button>
              </div>
            </>
          ) : (
            <>
              <h3 style={{ marginTop: 0 }}>Android Google Drive Access</h3>
              {driveAccess}
              {ownKeys}
              <p className="muted">Paste a Google Drive OAuth access token to browse your 5 TB Drive directly from Reefora Drop on Android.</p>
              <div className="row" style={{ gap: 8 }}>
                <input
                  className="grow"
                  type="password"
                  placeholder="ya29...."
                  value={androidToken}
                  onChange={(e) => setAndroidToken(e.target.value)}
                />
                <button
                  className="primary"
                  onClick={() => {
                    localStorage.setItem(ANDROID_TOKEN_KEY, androidToken.trim());
                    localStorage.removeItem(ANDROID_FULL_KEY); // unknown for a token from elsewhere
                    setAndroidFull(true);
                    setSubTab('browse');
                  }}
                >
                  Save Token
                </button>
              </div>
            </>
          )}
        </div>
      )}
    </section>
  );
}
