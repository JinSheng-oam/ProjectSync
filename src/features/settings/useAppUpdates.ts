import { useEffect, useState } from 'react';
import { api } from '../../services/api';
import { getErrorMessage } from '../../services/errorMessage';

type Installer = { name: string; size: number };
type UpdateResult =
  | { status: 'idle' | 'current' | 'noRelease' }
  | { status: 'missingInstaller'; version: string }
  | { status: 'available'; version: string; installers: Installer[] }
  | { status: 'failed'; message: string };
type UpdateSnapshot = {
  currentVersion: string;
  automatic: boolean;
  checkedAt: number | null;
  checking: boolean;
  proxyMode: string;
  proxyUrl: string;
  result: UpdateResult;
};
type DownloadProgress = { received: number; total: number };

export function useAppUpdates() {
  const [snapshot, setSnapshot] = useState<UpdateSnapshot | null>(null);
  const [error, setError] = useState('');
  const [request, setRequest] = useState<'check' | 'setting' | 'download' | 'install' | 'proxy' | null>(null);
  const [download, setDownload] = useState<(DownloadProgress & { name: string }) | null>(null);
  const [savedPath, setSavedPath] = useState('');

  useEffect(() => {
    if (!api.isTauri) return;
    let active = true;
    let eventReceived = false;
    let unlisten: (() => void) | undefined;
    async function subscribe() {
      const { listen } = await import('@tauri-apps/api/event');
      if (!active) return;
      const unsubscribe = await listen<UpdateSnapshot>('app://update-state', ({ payload }) => {
        if (!active) return;
        eventReceived = true;
        setSnapshot(payload);
      });
      if (!active) { unsubscribe(); return; }
      unlisten = unsubscribe;
      const { invoke } = await import('@tauri-apps/api/core');
      const current = await invoke<UpdateSnapshot>('get_update_state');
      if (active && !eventReceived) setSnapshot(current);
    }
    void subscribe().catch((reason: unknown) => {
      if (active) setError(getErrorMessage(reason, '无法读取更新状态'));
    });
    return () => { active = false; unlisten?.(); };
  }, []);

  async function check() {
    setError('');
    setRequest('check');
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      await invoke<UpdateSnapshot>('check_app_update');
    } catch (reason: unknown) {
      setError(getErrorMessage(reason, '检查更新失败'));
    } finally {
      setRequest(null);
    }
  }

  async function setAutomatic(enabled: boolean) {
    setError('');
    setRequest('setting');
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      await invoke('set_auto_update_check', { enabled });
    } catch (reason: unknown) {
      setError(getErrorMessage(reason, '保存自动检查设置失败'));
    } finally {
      setRequest(null);
    }
  }

  async function downloadInstaller(version: string, installer: Installer) {
    setError('');
    setSavedPath('');
    setRequest('download');
    setDownload({ name: installer.name, received: 0, total: installer.size });
    let active = true;
    try {
      const { Channel, invoke } = await import('@tauri-apps/api/core');
      const progress = new Channel<DownloadProgress>((payload) => {
        if (active) setDownload({ name: installer.name, ...payload });
      });
      setSavedPath(await invoke<string>('download_app_update', { version, name: installer.name, progress }));
    } catch (reason: unknown) {
      setError(getErrorMessage(reason, '下载安装包失败'));
    } finally {
      active = false;
      setDownload(null);
      setRequest(null);
    }
  }

  async function installInstaller(path: string) {
    setError('');
    setRequest('install');
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      await invoke('install_app_update', { path });
    } catch (reason: unknown) {
      setError(getErrorMessage(reason, '启动安装失败'));
      setRequest(null);
    }
  }

  async function setProxy(mode: string, url: string) {
    setError('');
    setRequest('proxy');
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      setSnapshot(await invoke<UpdateSnapshot>('set_update_proxy', { mode, url }));
    } catch (reason: unknown) {
      setError(getErrorMessage(reason, '保存代理设置失败'));
    } finally {
      setRequest(null);
    }
  }

  return { snapshot, error, request, download, savedPath, check, setAutomatic, downloadInstaller, installInstaller, setProxy };
}

export type AppUpdateController = ReturnType<typeof useAppUpdates>;
