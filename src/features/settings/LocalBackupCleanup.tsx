import { useEffect, useState } from 'react';
import { HardDrive } from 'lucide-react';
import { SelectMenu } from '../../components/common/SelectMenu';
import { Button, Modal } from '../../components/common/UIComponents';
import { api } from '../../services/api';
import { getErrorMessage } from '../../services/errorMessage';
import type { LocalBackupInventory, LocalBackupItem, LocalBackupRoot } from '../../types/dto';

const LIMIT = 200;
const sizeText = (bytes: number) => {
  if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(2)} GB`;
  if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} MB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${bytes} B`;
};
const sumSize = (items: LocalBackupItem[]) => sizeText(items.reduce((sum, item) => sum + item.size, 0));

export function LocalBackupCleanup() {
  const [roots, setRoots] = useState<LocalBackupRoot[]>([]);
  const [selection, setSelection] = useState('');
  const rootId = roots.some((root) => root.id === selection) ? selection : roots[0]?.id ?? '';
  const [inventory, setInventory] = useState<(LocalBackupInventory & { rootId: string; offset: number }) | null>(null);
  const [selected, setSelected] = useState<Set<string>>(() => new Set());
  const [confirm, setConfirm] = useState<LocalBackupItem[] | null>(null);
  const [busy, setBusy] = useState<'roots' | 'scan' | 'clean' | null>('roots');
  const [error, setError] = useState('');
  const [report, setReport] = useState('');
  const [failures, setFailures] = useState<Map<string, string>>(() => new Map());
  const current = inventory?.rootId === rootId ? inventory : null;
  const files = current?.files ?? [];
  const eligible = files.filter((file) => !file.protected);
  const chosen = eligible.filter((file) => selected.has(file.path));
  const firstBatch = eligible.slice(0, LIMIT);
  const batchSelected = firstBatch.length > 0 && firstBatch.every((file) => selected.has(file.path));

  useEffect(() => {
    let active = true;
    api.listLocalBackupRoots().then((items) => { if (active) setRoots(items); })
      .catch((reason: unknown) => { if (active) setError(getErrorMessage(reason, '读取本地备份项目失败')); })
      .finally(() => { if (active) setBusy(null); });
    return () => { active = false; };
  }, []);

  const refreshRoots = async () => {
    setBusy('roots'); setError(''); setReport(''); setInventory(null); setSelected(new Set());
    try { setRoots(await api.listLocalBackupRoots()); }
    catch (reason) { setError(getErrorMessage(reason, '读取本地备份项目失败')); }
    finally { setBusy(null); }
  };

  const scan = async (offset = 0) => {
    setBusy('scan'); setError(''); setReport(''); setFailures(new Map()); setInventory(null); setSelected(new Set());
    try { setInventory({ ...await api.listLocalBackups(rootId, offset), rootId, offset }); }
    catch (reason) { setError(getErrorMessage(reason, '读取本地备份失败')); }
    finally { setBusy(null); }
  };

  const clean = async () => {
    if (!confirm) return;
    setConfirm(null); setBusy('clean'); setError(''); setReport(''); setFailures(new Map());
    try {
      const result = await api.cleanLocalBackups(rootId, confirm);
      const removed = new Set(result.removed);
      setInventory((previous) => previous && { ...previous, files: previous.files.filter((file) => !removed.has(file.path)) });
      setSelected(new Set(result.failures.map(([path]) => path)));
      setFailures(new Map(result.failures));
      setReport(`已清理 ${removed.size} 项（${sumSize(confirm.filter((file) => removed.has(file.path)))}）${result.failures.length ? `，${result.failures.length} 项未清理` : ''}。`);
      try {
        const offset = current?.offset ?? 0;
        setInventory({ ...await api.listLocalBackups(rootId, offset), rootId, offset });
      } catch {
        setError('清理已完成，但刷新列表失败；请重新扫描。');
      }
    } catch (reason) { setError(getErrorMessage(reason, '本地备份清理失败')); }
    finally { setBusy(null); }
  };

  return (
    <section className="space-y-4 rounded-2xl border border-slate-200 bg-white p-5 dark:border-slate-800 dark:bg-slate-900">
      <div>
        <h3 className="flex items-center gap-2 text-sm font-semibold text-slate-900 dark:text-slate-100">
          <HardDrive aria-hidden="true" className="h-4 w-4 text-indigo-600 dark:text-indigo-400" />本地备份
        </h3>
        <p className="mt-1 text-xs text-slate-600 dark:text-slate-300">查看本机回收站和冲突处理产生的备份。恢复记录仍在使用的文件会保留。</p>
      </div>
      <fieldset disabled={busy !== null} className="flex min-w-0 flex-wrap items-center gap-2">
        {rootId && <SelectMenu label="备份项目" value={rootId} options={roots.map((root) => ({ value: root.id, label: root.name }))}
          onChange={(id) => { setSelection(id); setInventory(null); setSelected(new Set()); setError(''); setReport(''); setFailures(new Map()); }} />
        }
        {rootId && <Button variant="secondary" size="sm" disabled={busy !== null} onClick={() => scan()}>{busy === 'scan' ? '正在扫描…' : '扫描本地备份'}</Button>}
        <Button variant="ghost" size="sm" disabled={busy !== null} onClick={refreshRoots}>刷新项目</Button>
      </fieldset>
      {!rootId && busy === null && !error && <p className="text-xs text-slate-600 dark:text-slate-300">没有发现本地备份项目。</p>}
      {busy === 'roots' && <p className="text-xs text-slate-600 dark:text-slate-300">正在读取备份项目…</p>}
      {error && <p role="alert" className="text-xs text-rose-700 dark:text-rose-300">{error}</p>}
      {report && <p role="status" className="text-xs text-slate-700 dark:text-slate-200">{report}</p>}
      {current && <div className="space-y-2 border-t border-slate-200 pt-3 dark:border-slate-800">
        {files.length === 0 ? <p className="text-xs text-slate-600 dark:text-slate-300">本次未发现可列出的备份。</p> : <>
          <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-slate-600 dark:text-slate-300">
            <span>{files.length} 项 · {sumSize(files)}</span>
            <div className="flex flex-wrap items-center gap-2">
              {firstBatch.length > 0 && <Button variant="ghost" size="sm" disabled={busy !== null} onClick={() => setSelected(batchSelected ? new Set() : new Set(firstBatch.map((file) => file.path)))}>
                {batchSelected ? '取消选择' : eligible.length > LIMIT ? '选择前 200 项' : '全选可清理项'}
              </Button>}
              <Button variant="danger" size="sm" disabled={!chosen.length || busy !== null} onClick={() => setConfirm(chosen)}>{busy === 'clean' ? '正在清理…' : `清理所选（${chosen.length}）`}</Button>
            </div>
          </div>
          <ul aria-label="本地备份列表" className="max-h-80 divide-y divide-slate-200 overflow-auto border-y border-slate-200 dark:divide-slate-800 dark:border-slate-800">
            {files.map((file) => <li key={file.path} className="space-y-1 px-1 py-2 text-xs">
              <label className="flex items-start gap-2">
                <input type="checkbox" className="mt-0.5 shrink-0" checked={selected.has(file.path)}
                  disabled={busy !== null || file.protected || (chosen.length >= LIMIT && !selected.has(file.path))}
                  onChange={(event) => { const checked = event.target.checked; setSelected((previous) => {
                    const next = new Set(previous); if (checked) next.add(file.path); else next.delete(file.path); return next;
                  }); }} />
                <span className="min-w-0 flex-1">
                  <code className="break-all text-slate-900 dark:text-slate-100">{file.displayPath}</code>
                  <span className="mt-1 block text-slate-600 dark:text-slate-300">{sizeText(file.size)} · {new Date(file.createdAt).toLocaleString()}{file.protected && ' · 恢复记录正在使用，已保护'}</span>
                </span>
              </label>
              {failures.has(file.path) && <p className="pl-6 text-rose-700 dark:text-rose-300">{failures.get(file.path)}</p>}
            </li>)}
          </ul>
        </>}
        {(current.offset > 0 || current.truncated) && <div className="flex items-center justify-end gap-2 text-xs text-slate-600 dark:text-slate-300">
          <Button variant="ghost" size="sm" disabled={busy !== null || current.offset === 0} onClick={() => scan(Math.max(0, current.offset - LIMIT))}>上一页</Button>
          <span>第 {Math.floor(current.offset / LIMIT) + 1} 页</span>
          <Button variant="ghost" size="sm" disabled={busy !== null || !current.truncated} onClick={() => scan(current.offset + LIMIT)}>下一页</Button>
        </div>}
      </div>}
      <Modal isOpen={confirm !== null} onClose={() => setConfirm(null)} title="永久删除所选本地备份？" footer={<>
        <Button variant="secondary" onClick={() => setConfirm(null)}>取消</Button>
        <Button variant="danger" onClick={clean}>永久删除</Button>
      </>}>
        <p className="text-sm text-slate-700 dark:text-slate-200">将清理 {confirm?.length ?? 0} 项（{sumSize(confirm ?? [])}）。删除后无法从 ProjectSync 回收站恢复。</p>
      </Modal>
    </section>
  );
}
