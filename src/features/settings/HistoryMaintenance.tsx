import { useState } from 'react';
import { History } from 'lucide-react';
import { SelectMenu } from '../../components/common/SelectMenu';
import { Button, Modal } from '../../components/common/UIComponents';
import { api } from '../../services/api';
import { getErrorMessage } from '../../services/errorMessage';
import type { HistoryCleanupDto } from '../../types/dto';

export function HistoryMaintenance({ onSaved }: { onSaved: () => Promise<void> }) {
  const [days, setDays] = useState('90');
  const [preview, setPreview] = useState<HistoryCleanupDto | null>(null);
  const [history, setHistory] = useState(false);
  const [tasks, setTasks] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState<'preview' | 'clean' | null>(null);
  const [error, setError] = useState('');
  const [report, setReport] = useState('');

  const inspect = async () => {
    setBusy('preview'); setError(''); setReport(''); setPreview(null);
    setHistory(false); setTasks(false);
    try { setPreview(await api.previewHistoryCleanup(Number(days))); }
    catch (cause: unknown) { setError(getErrorMessage(cause, '无法统计历史记录')); }
    finally { setBusy(null); }
  };

  const clean = async () => {
    if (!preview) return;
    setConfirm(false); setBusy('clean'); setError(''); setReport('');
    try {
      const removed = await api.cleanHistoryRecords(preview.before, history, tasks);
      setPreview(null); setHistory(false); setTasks(false);
      setReport(`已清理 ${removed.history} 条成功日志、${removed.tasks} 项已完成任务。数据库空闲空间可供后续记录复用。`);
      await onSaved();
    } catch (cause: unknown) { setError(getErrorMessage(cause, '清理历史记录失败')); }
    finally { setBusy(null); }
  };

  return (
    <section className="space-y-4 rounded-2xl border border-slate-200 bg-white p-5 dark:border-slate-800 dark:bg-slate-900">
      <h3 className="flex items-center gap-2 text-sm font-semibold text-slate-900 dark:text-slate-100">
        <History aria-hidden="true" className="h-4 w-4 text-indigo-600 dark:text-indigo-400" /> 历史记录清理
      </h3>
      <fieldset disabled={busy !== null} className="flex flex-wrap items-center gap-2">
        <SelectMenu label="保留最近" value={days} options={[
          { value: '30', label: '保留最近 30 天' }, { value: '90', label: '保留最近 90 天' },
          { value: '180', label: '保留最近 180 天' }, { value: '365', label: '保留最近 1 年' },
        ]} onChange={(value) => { setDays(value); setPreview(null); setReport(''); }} />
        <Button variant="secondary" size="sm" disabled={busy !== null} onClick={inspect}>{busy === 'preview' ? '正在统计…' : '统计可清理记录'}</Button>
      </fieldset>
      {preview && <div className="space-y-3 border-t border-slate-200 pt-3 text-xs dark:border-slate-800">
        <label className="flex items-center gap-2 text-slate-700 dark:text-slate-200">
          <input type="checkbox" checked={history} disabled={busy !== null || preview.history === 0} onChange={(event) => setHistory(event.target.checked)} />
          成功日志：{preview.history} 条
        </label>
        <label className="flex items-center gap-2 text-slate-700 dark:text-slate-200">
          <input type="checkbox" checked={tasks} disabled={busy !== null || preview.tasks === 0} onChange={(event) => setTasks(event.target.checked)} />
          已完成或已取消任务：{preview.tasks} 项
        </label>
        <p className="text-slate-600 dark:text-slate-300">失败记录、待处理任务、同步基线和备份会保留。</p>
        <Button variant="danger" size="sm" disabled={busy !== null || (!history && !tasks)} onClick={() => setConfirm(true)}>
          {busy === 'clean' ? '正在清理…' : '清理所选记录'}
        </Button>
      </div>}
      {error && <p role="alert" className="text-xs text-rose-700 dark:text-rose-300">{error}</p>}
      {report && <p role="status" className="text-xs text-slate-700 dark:text-slate-200">{report}</p>}
      <Modal isOpen={confirm} onClose={() => setConfirm(false)} title="清理所选历史记录？" footer={<>
        <Button variant="secondary" onClick={() => setConfirm(false)}>取消</Button>
        <Button variant="danger" onClick={clean}>确认清理</Button>
      </>}>
        <p className="text-sm text-slate-700 dark:text-slate-200">
          将删除 {history ? preview?.history ?? 0 : 0} 条成功日志和 {tasks ? preview?.tasks ?? 0 : 0} 项已完成任务，删除后无法恢复。
        </p>
      </Modal>
    </section>
  );
}
