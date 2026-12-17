import { useEffect, useRef, useState } from 'react';
import { Download, RefreshCw, ShieldCheck } from 'lucide-react';
import { Button } from '../../components/common/UIComponents';
import { SelectMenu } from '../../components/common/SelectMenu';
import { api } from '../../services/api';
import type { AppUpdateController } from './useAppUpdates';

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(bytes < 10 * 1024 ? 1 : 0)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

function formatRemaining(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return '';
  if (seconds < 60) return `${Math.max(1, Math.ceil(seconds))} 秒`;
  const minutes = Math.floor(seconds / 60);
  const rest = Math.ceil(seconds % 60);
  return rest > 0 ? `${minutes} 分 ${rest} 秒` : `${minutes} 分钟`;
}

export function AppUpdateSettings({ updates }: { updates: AppUpdateController }) {
  const { snapshot, request, download, savedPath, error } = updates;
  const [proxyMode, setProxyMode] = useState('system');
  const [proxyUrl, setProxyUrl] = useState('');
  const [speed, setSpeed] = useState(0);
  const sample = useRef<{ at: number; received: number } | null>(null);
  useEffect(() => {
    if (!snapshot) return;
    setProxyMode(snapshot.proxyMode);
    setProxyUrl(snapshot.proxyUrl);
  }, [snapshot?.proxyMode, snapshot?.proxyUrl]);
  useEffect(() => {
    if (!download) {
      sample.current = null;
      setSpeed(0);
      return;
    }
    const now = Date.now();
    const verifying = download.total <= 0 || download.received >= download.total;
    if (verifying) {
      sample.current = { at: now, received: download.received };
      setSpeed(0);
      return;
    }
    const previous = sample.current;
    if (!previous) {
      sample.current = { at: now, received: download.received };
      return;
    }
    const elapsed = now - previous.at;
    if (elapsed < 250) return;
    const instant = ((download.received - previous.received) / elapsed) * 1000;
    sample.current = { at: now, received: download.received };
    setSpeed((current) => (current > 0 ? Math.round(current * 0.65 + instant * 0.35) : Math.round(instant)));
  }, [download]);
  if (!api.isTauri) return null;

  const result = snapshot?.result;
  const checking = snapshot?.checking || request === 'check';
  const progress = download && download.total > 0
    ? Math.min(100, Math.floor((download.received / download.total) * 100))
    : 0;
  const verifying = download !== null && (download.total <= 0 || download.received >= download.total);
  const remaining = !verifying && download && speed > 0
    ? formatRemaining(Math.max(0, download.total - download.received) / speed)
    : '';
  return (
    <section className="space-y-4 rounded-2xl border border-slate-200 bg-white p-5 shadow-soft-sm dark:border-slate-800 dark:bg-slate-900">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h3 className="text-sm font-semibold">应用更新</h3>
          {snapshot && <p className="mt-1 text-xs text-slate-600 dark:text-slate-300">当前版本 {snapshot.currentVersion}</p>}
        </div>
        <Button variant="secondary" size="sm" onClick={updates.check}
          disabled={!snapshot || !!request || !!checking} className="gap-1.5">
          <RefreshCw className={`h-3.5 w-3.5 ${checking ? 'animate-spin' : ''}`} />
          {checking ? '检查中…' : '检查更新'}
        </Button>
      </div>

      <label className="flex items-center justify-between gap-4 rounded-xl border border-slate-200 bg-slate-50 p-3.5 text-xs dark:border-slate-700 dark:bg-slate-800/50">
        <span>
          <span className="block font-medium">自动检查更新</span>
          <span className="mt-1 block text-slate-600 dark:text-slate-300">启动后检查一次，运行期间每 24 小时检查。</span>
        </span>
        <input type="checkbox" className="h-4 w-4 shrink-0 rounded text-indigo-600"
          disabled={!snapshot || !!request} checked={snapshot?.automatic ?? false}
          onChange={(event) => void updates.setAutomatic(event.target.checked)} />
      </label>

      <div className="space-y-2 rounded-xl border border-slate-200 bg-slate-50 p-3.5 text-xs dark:border-slate-700 dark:bg-slate-800/50">
        <div className="flex items-center justify-between gap-4">
          <span>
            <span className="block font-medium">更新代理</span>
            <span className="mt-1 block text-slate-600 dark:text-slate-300">
              检查更新与下载安装包时使用，不影响 WebDAV 同步和 AI 请求；保存后立即生效。
            </span>
          </span>
          <SelectMenu
            label="更新代理"
            className="w-36 shrink-0"
            value={proxyMode}
            options={[
              { value: 'system', label: '跟随系统代理' },
              { value: 'manual', label: '手动代理' },
              { value: 'off', label: '不使用代理' },
            ]}
            onChange={(mode) => {
              setProxyMode(mode);
              if (mode !== 'manual') void updates.setProxy(mode, '');
            }}
          />
        </div>
        {proxyMode === 'manual' && (
          <div className="flex flex-wrap items-center gap-2">
            <input
              aria-label="手动代理地址"
              className="min-w-[220px] flex-1 rounded-lg border border-slate-200 bg-white px-3 py-2 text-xs text-slate-900 focus:border-indigo-500 focus:outline-none dark:border-slate-700 dark:bg-slate-900 dark:text-slate-100"
              placeholder="http://127.0.0.1:7890"
              value={proxyUrl}
              onChange={(event) => setProxyUrl(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === 'Enter' && proxyUrl.trim() && !request) void updates.setProxy('manual', proxyUrl);
              }}
            />
            <Button variant="secondary" size="sm" disabled={!!request || !proxyUrl.trim()}
              onClick={() => void updates.setProxy('manual', proxyUrl)}>
              {request === 'proxy' ? '保存中…' : '保存代理'}
            </Button>
          </div>
        )}
      </div>

      <div role="status" className="space-y-1 text-xs text-slate-600 dark:text-slate-300">
        {result?.status === 'current' && <p>当前已是最新版本。</p>}
        {result?.status === 'noRelease' && <p>GitHub 暂无公开正式版本。</p>}
        {result?.status === 'missingInstaller' && <p>发现 {result.version}，但没有适用于此设备且可校验的安装包。</p>}
        {snapshot?.checkedAt != null && <p>上次检查 {new Date(snapshot.checkedAt).toLocaleString()}</p>}
      </div>

      {result?.status === 'available' && (
        <div className="space-y-2 border-t border-slate-200 pt-3 dark:border-slate-700">
          <p className="text-sm font-medium">新版本 {result.version}</p>
          {result.installers.length > 1 && <p className="text-xs text-slate-600 dark:text-slate-300">请选择与当前安装相同的格式。</p>}
          <div className="flex flex-wrap gap-2">
            {result.installers.map((installer) => (
              <Button key={installer.name} variant="primary" size="sm" disabled={!!request || !!checking}
                onClick={() => void updates.downloadInstaller(result.version, installer)} className="gap-1.5">
                <Download className="h-3.5 w-3.5" />
                下载 {installer.name.endsWith('.msi') ? 'MSI' : 'EXE'} · {(installer.size / 1024 / 1024).toFixed(1)} MB
              </Button>
            ))}
          </div>
        </div>
      )}
      {download && (
        <div className="space-y-3 rounded-xl border border-slate-200 bg-slate-50 p-3.5 text-xs dark:border-slate-700 dark:bg-slate-800/50">
          <div className="flex items-center justify-between gap-3">
            <div className="flex min-w-0 items-center gap-2.5">
              <span className={`flex h-8 w-8 shrink-0 items-center justify-center rounded-lg border ${verifying ? 'border-emerald-200 bg-emerald-50 text-emerald-600 dark:border-emerald-800 dark:bg-emerald-950/60 dark:text-emerald-300' : 'border-indigo-200 bg-indigo-50 text-indigo-600 dark:border-indigo-800 dark:bg-indigo-950/60 dark:text-indigo-300'}`}>
                {verifying ? <ShieldCheck className="h-4 w-4" /> : <Download className="h-4 w-4" />}
              </span>
              <div className="min-w-0">
                <p role="status" className="truncate font-medium text-slate-900 dark:text-slate-100">
                  {verifying ? '正在校验并保存安装包…' : '正在下载安装包'}
                </p>
                <p className="mt-0.5 truncate font-mono text-[11px] text-slate-500 dark:text-slate-400" title={download.name}>{download.name}</p>
              </div>
            </div>
            <span className="shrink-0 font-mono text-lg font-semibold tabular-nums leading-none text-indigo-700 dark:text-indigo-300">
              {progress}<span className="ml-0.5 text-[11px] font-medium text-slate-500 dark:text-slate-400">%</span>
            </span>
          </div>
          <div
            role="progressbar"
            aria-label={download.name}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={progress}
            aria-valuetext={`${progress}%`}
            className="relative h-2.5 w-full overflow-hidden rounded-full bg-slate-200/90 dark:bg-slate-700/80"
          >
            <div
              className={`relative h-full overflow-hidden rounded-full bg-gradient-to-r from-indigo-500 via-indigo-500 to-violet-500 transition-[width] duration-300 ease-out ${verifying ? 'animate-pulse' : ''}`}
              style={{ width: `${progress}%` }}
            >
              {!verifying && progress > 0 && (
                <span aria-hidden="true" className="pointer-events-none absolute inset-y-0 left-0 w-1/3 animate-shimmer bg-gradient-to-r from-transparent via-white/45 to-transparent motion-reduce:animate-none" />
              )}
            </div>
          </div>
          <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1 font-mono text-[11px] text-slate-500 dark:text-slate-400">
            <span className="tabular-nums">{formatBytes(download.received)} / {formatBytes(download.total)}</span>
            <span className="tabular-nums">
              {verifying
                ? 'SHA-256 完整性校验'
                : [speed > 0 ? `${formatBytes(speed)}/s` : '', remaining ? `剩余约 ${remaining}` : ''].filter(Boolean).join(' · ') || '准备接收数据…'}
            </span>
          </div>
        </div>
      )}
      {savedPath && (
        <div role="status" className="space-y-2 text-xs text-emerald-700 dark:text-emerald-300">
          <p>安装包已校验并保存。</p>
          <div className="flex flex-wrap items-center gap-2">
            <Button variant="primary" size="sm" onClick={() => void updates.installInstaller(savedPath)}
              disabled={!!request} className="gap-1.5">
              <Download className="h-3.5 w-3.5" />
              {request === 'install' ? '正在启动安装…' : '立即安装并重启'}
            </Button>
            <span className="text-slate-600 dark:text-slate-300">安装时 ProjectSync 会退出，完成后自动重新打开。</span>
          </div>
          <p className="break-all font-mono select-all">{savedPath}</p>
        </div>
      )}
      {(error || result?.status === 'failed') && (
        <p role="alert" className="text-xs text-rose-700 dark:text-rose-300">
          {error || (result?.status === 'failed' ? result.message : '')}
        </p>
      )}
    </section>
  );
}
