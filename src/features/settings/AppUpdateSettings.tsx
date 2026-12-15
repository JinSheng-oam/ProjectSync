import { useEffect, useState } from 'react';
import { Download, RefreshCw } from 'lucide-react';
import { Button } from '../../components/common/UIComponents';
import { api } from '../../services/api';
import type { AppUpdateController } from './useAppUpdates';

export function AppUpdateSettings({ updates }: { updates: AppUpdateController }) {
  const { snapshot, request, download, savedPath, error } = updates;
  const [proxyMode, setProxyMode] = useState('system');
  const [proxyUrl, setProxyUrl] = useState('');
  useEffect(() => {
    if (!snapshot) return;
    setProxyMode(snapshot.proxyMode);
    setProxyUrl(snapshot.proxyUrl);
  }, [snapshot?.proxyMode, snapshot?.proxyUrl]);
  if (!api.isTauri) return null;

  const result = snapshot?.result;
  const checking = snapshot?.checking || request === 'check';
  const progress = download ? Math.floor(download.received / download.total * 100) : 0;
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
          <select
            aria-label="更新代理"
            className="shrink-0 rounded-lg border border-slate-200 bg-white px-2 py-1 text-xs text-slate-900 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-100"
            disabled={!snapshot || !!request}
            value={proxyMode}
            onChange={(event) => {
              const mode = event.target.value;
              setProxyMode(mode);
              if (mode !== 'manual') void updates.setProxy(mode, '');
            }}
          >
            <option value="system">跟随系统代理</option>
            <option value="manual">手动代理</option>
            <option value="off">不使用代理</option>
          </select>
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
        <div className="space-y-1.5 text-xs">
          <p role="status">{progress === 100 ? '正在校验并保存安装包…' : `正在下载 ${progress}%`}</p>
          <progress aria-label={download.name} value={download.received} max={download.total}
            className="h-2 w-full accent-indigo-600" />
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
