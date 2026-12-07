import { useState, useEffect, useCallback, useRef } from 'react';
import {
  SyncRootDto,
  WebDavAccountDto,
  ConflictItemDto,
  TaskDto,
  HistoryItemDto,
  ConflictResolution,
  AiMergePreviewDto,
} from '../types/dto';
import { api } from '../services/api';
import { getErrorMessage } from '../services/errorMessage';

export type ActiveNav =
  | 'overview'
  | 'projects'
  | 'project_detail'
  | 'webdav'
  | 'conflicts'
  | 'history'
  | 'ai'
  | 'settings';

export interface AiMergeMessage {
  id: string;
  role: 'user' | 'assistant';
  content: string;
  timestamp: number;
}

export interface AiMergeSession {
  conflictId: string;
  relativePath: string;
  status: 'idle' | 'merging' | 'ready' | 'applying' | 'error';
  preview: AiMergePreviewDto | null;
  suggestions: string;
  messages: AiMergeMessage[];
  error: string | null;
  isOpen: boolean;
}

export function needsFreshMerge(message: string | null) {
  return /LOCAL_FILE_CHANGED|DAV_PRECONDITION_FAILED|HASH_MISMATCH|AI_MERGE_PREVIEW_STALE|AI_MERGE_PREVIEW_EXPIRED/.test(message ?? '');
}

export function aiMergeNotNeeded(message: string | null) {
  return /AI_MERGE_NOT_NEEDED/.test(message ?? '');
}

type DataSlice = 'roots' | 'accounts' | 'conflicts' | 'tasks' | 'history' | 'settings';
const ALL_SLICES: DataSlice[] = ['roots', 'accounts', 'conflicts', 'tasks', 'history', 'settings'];
type TransferProgress = {
  rootId: string;
  taskId: string;
  path: string;
  operation: TaskDto['action'];
  bytesTransferred: number;
  totalBytes: number;
};

export function useSyncStore() {
  const [theme, setTheme] = useState<'dark' | 'light'>(() => {
    if (typeof window !== 'undefined') {
      const saved = localStorage.getItem('projectsync-theme');
      if (saved === 'light' || saved === 'dark') return saved;
    }
    return 'light';
  });

  const [currentNav, setCurrentNav] = useState<ActiveNav>('overview');
  const [selectedProjectId, setSelectedProjectId] = useState<string | null>(null);
  const [roots, setRoots] = useState<SyncRootDto[]>([]);
  const [accounts, setAccounts] = useState<WebDavAccountDto[]>([]);
  const [conflicts, setConflicts] = useState<ConflictItemDto[]>([]);
  const [tasks, setTasks] = useState<TaskDto[]>([]);
  const [history, setHistory] = useState<HistoryItemDto[]>([]);
  const [deviceName, setDeviceName] = useState('');
  const [isWizardOpen, setIsWizardOpen] = useState(false);
  const [loading, setLoading] = useState(true);
  const [bannerAlert, setBannerAlert] = useState<string | null>(null);
  const [aiSession, setAiSession] = useState<AiMergeSession | null>(null);
  const [aiMergeQueue, setAiMergeQueue] = useState<string[]>([]);
  const [mergeResults, setMergeResults] = useState({ applied: 0, skipped: 0, failed: 0 });
  const [eventsReady, setEventsReady] = useState(false);
  const refreshVersions = useRef<Record<DataSlice, number>>({ roots: 0, accounts: 0, conflicts: 0, tasks: 0, history: 0, settings: 0 });
  const pendingSlices = useRef(new Set<DataSlice>());
  const refreshTimer = useRef<number | null>(null);
  const progressByTaskId = useRef(new Map<string, number>());
  const aiOperationInFlight = useRef(false);

  useEffect(() => {
    if (typeof document !== 'undefined') {
      if (theme === 'dark') {
        document.documentElement.classList.add('dark');
      } else {
        document.documentElement.classList.remove('dark');
      }
      localStorage.setItem('projectsync-theme', theme);
    }
  }, [theme]);

  const toggleTheme = useCallback(() => {
    setTheme((prev) => (prev === 'dark' ? 'light' : 'dark'));
  }, []);

  useEffect(() => {
    if (!api.isTauri) return;
    const onOnline = () => { void api.notifyNetworkOnline().catch((error: unknown) => console.error('Network recovery notification failed', error)); };
    window.addEventListener('online', onOnline);
    return () => window.removeEventListener('online', onOnline);
  }, []);

  const refreshSlices = useCallback(async (slices: DataSlice[]) => {
    const results = await Promise.allSettled(slices.map(async (slice) => {
      const version = ++refreshVersions.current[slice];
      const isCurrent = () => refreshVersions.current[slice] === version;
      switch (slice) {
        case 'roots': {
          const value = await api.listSyncRoots();
          if (isCurrent()) setRoots(value);
          break;
        }
        case 'accounts': {
          const value = await api.listWebDavAccounts();
          if (isCurrent()) setAccounts(value);
          break;
        }
        case 'conflicts': {
          const value = await api.listConflicts();
          if (isCurrent()) setConflicts(value);
          break;
        }
        case 'tasks': {
          const value = await api.getPendingTasks();
          if (!isCurrent()) break;
          const activeIds = new Set(value.map((task) => task.id));
          for (const id of progressByTaskId.current.keys()) {
            if (!activeIds.has(id)) progressByTaskId.current.delete(id);
          }
          setTasks(value.map((task) => ({
            ...task, bytesTransferred: progressByTaskId.current.get(task.id) ?? task.bytesTransferred,
          })));
          break;
        }
        case 'history': {
          const value = await api.querySyncHistory();
          if (isCurrent()) setHistory(value);
          break;
        }
        case 'settings': {
          const value = await api.getAppSettings();
          if (isCurrent() && value) setDeviceName(value.deviceName);
          break;
        }
      }
    }));
    for (const result of results) {
      if (result.status === 'rejected') console.error('ProjectSync data refresh failed', result.reason);
    }
  }, []);

  const refreshAll = useCallback(async () => {
    try { await refreshSlices(ALL_SLICES); }
    finally { setLoading(false); }
  }, [refreshSlices]);

  const scheduleRefresh = useCallback((...slices: DataSlice[]) => {
    slices.forEach((slice) => pendingSlices.current.add(slice));
    if (refreshTimer.current !== null) return;
    refreshTimer.current = window.setTimeout(() => {
      refreshTimer.current = null;
      const pending = [...pendingSlices.current];
      pendingSlices.current.clear();
      void refreshSlices(pending);
    }, 200);
  }, [refreshSlices]);

  useEffect(() => {
    void refreshAll();
    const interval = setInterval(() => {
      if (document.visibilityState === 'visible') void refreshAll();
    }, api.isTauri && eventsReady ? 60_000 : 6000);
    const onVisible = () => { if (document.visibilityState === 'visible') void refreshAll(); };
    document.addEventListener('visibilitychange', onVisible);
    return () => { clearInterval(interval); document.removeEventListener('visibilitychange', onVisible); };
  }, [refreshAll, eventsReady]);

  useEffect(() => {
    if (!api.isTauri) return;
    let mounted = true;
    let progressFrame: number | null = null;
    const progressQueue = new Map<string, TransferProgress>();
    const unlisteners: Array<() => void> = [];
    const flushProgress = () => {
      progressFrame = null;
      if (!mounted || progressQueue.size === 0) return;
      const updates = new Map(progressQueue);
      progressQueue.clear();
      const now = Date.now();
      setTasks((current) => {
        const existingIds = new Set(current.map((task) => task.id));
        const existing = current.map((task) => {
          const progress = updates.get(task.id);
          if (!progress) return task;
          return { ...task, status: 'Running' as const, bytesTransferred: progress.bytesTransferred, totalBytes: progress.totalBytes };
        });
        const added: TaskDto[] = [...updates.values()].filter((progress) => !existingIds.has(progress.taskId)).map((progress) => ({
          id: progress.taskId, rootId: progress.rootId, path: progress.path, action: progress.operation,
          status: 'Running', bytesTransferred: progress.bytesTransferred, totalBytes: progress.totalBytes,
          retries: 0, createdAt: now, updatedAt: now,
        }));
        return [...added, ...existing];
      });
    };
    void import('@tauri-apps/api/event')
      .then(async ({ listen }) => {
        const subscriptions = await Promise.allSettled([
          listen<TransferProgress>('sync://progress', ({ payload }) => {
            refreshVersions.current.tasks++;
            progressByTaskId.current.set(payload.taskId, payload.bytesTransferred);
            progressQueue.set(payload.taskId, payload);
            if (progressFrame === null) progressFrame = window.requestAnimationFrame(flushProgress);
          }),
          ...(['sync://task-completed', 'sync://task-failed', 'sync://task-cancelled'] as const).map((eventName) =>
            listen<{ taskId: string }>(eventName, ({ payload }) => {
              refreshVersions.current.tasks++;
              progressQueue.delete(payload.taskId);
              progressByTaskId.current.delete(payload.taskId);
              scheduleRefresh('tasks', 'roots');
            })),
          listen('sync://conflict-created', () => scheduleRefresh('conflicts', 'roots')),
          listen('sync://history-updated', () => scheduleRefresh('history')),
          listen<{ rootId: string; status: SyncRootDto['status'] }>('sync://root-status', ({ payload }) => {
            refreshVersions.current.roots++;
            setRoots((current) => current.map((root) => root.id === payload.rootId ? { ...root, status: payload.status } : root));
            scheduleRefresh('roots');
          }),
          listen('sync://network-status', () => scheduleRefresh('accounts')),
        ]);
        for (const result of subscriptions) {
          if (result.status === 'fulfilled') {
            if (mounted) unlisteners.push(result.value);
            else result.value();
          } else {
            console.error('Failed to subscribe to sync events', result.reason);
          }
        }
        if (mounted) setEventsReady(subscriptions.every((result) => result.status === 'fulfilled'));
      })
      .catch((error: unknown) => console.error('Failed to subscribe to transfer progress', error));
    return () => {
      mounted = false;
      unlisteners.forEach((unlisten) => unlisten());
      if (progressFrame !== null) window.cancelAnimationFrame(progressFrame);
      progressQueue.clear();
      if (refreshTimer.current !== null) window.clearTimeout(refreshTimer.current);
      refreshTimer.current = null;
      pendingSlices.current.clear();
    };
  }, [scheduleRefresh]);

  const handleSyncNow = async (rootId: string) => {
    setRoots((prev) =>
      prev.map((r) => (r.id === rootId ? { ...r, status: 'SYNCING' } : r))
    );
    try {
      await api.syncNow(rootId);
    } catch (error: unknown) {
      setBannerAlert(`立即同步失败：${getErrorMessage(error, '同步请求失败')}`);
    } finally {
      await refreshAll();
    }
  };

  const handlePauseSync = async (rootId: string) => {
    setRoots((prev) =>
      prev.map((r) => (r.id === rootId ? { ...r, status: 'PAUSED' } : r))
    );
    try {
      await api.pauseSync(rootId);
    } catch (error: unknown) {
      setBannerAlert(`暂停同步失败：${getErrorMessage(error, '暂停请求失败')}`);
    } finally {
      await refreshAll();
    }
  };

  const handleResumeSync = async (rootId: string) => {
    setRoots((prev) =>
      prev.map((r) => (r.id === rootId ? { ...r, status: 'IDLE' } : r))
    );
    try {
      await api.resumeSync(rootId);
    } catch (error: unknown) {
      setBannerAlert(`恢复同步失败：${getErrorMessage(error, '恢复请求失败')}`);
    } finally {
      await refreshAll();
    }
  };

  const handleEnableSync = async (rootId: string) => {
    try {
      await api.enableSyncRoot(rootId);
      await refreshAll();
    } catch (error: unknown) {
      alert(getErrorMessage(error, '启用同步失败'));
    }
  };

  const handleRetryTask = async (taskId: string) => {
    try {
      await api.retryFailedTask(taskId);
      await refreshAll();
    } catch (error: unknown) {
      alert(getErrorMessage(error, '重试任务失败'));
    }
  };

  const handleCancelTask = async (taskId: string) => {
    try {
      await api.cancelSyncTask(taskId);
      await refreshAll();
    } catch (error: unknown) {
      setBannerAlert(`取消当前文件失败：${getErrorMessage(error, '取消任务失败')}`);
    }
  };

  const handleResolveConflict = async (conflictId: string, res: ConflictResolution) => {
    try {
      const resResult = await api.resolveConflict(conflictId, res);
      setBannerAlert(resResult.message);
      setTimeout(() => setBannerAlert(null), 7000);
      await refreshAll();
    } catch (e: unknown) {
      alert(getErrorMessage(e, '解决冲突失败'));
    }
  };

  const handleExcludeConflictFile = async (conflictId: string) => {
    try {
      const result = await api.excludeConflictFile(conflictId);
      setBannerAlert(result.message);
      setTimeout(() => setBannerAlert(null), 7000);
      await refreshAll();
    } catch (error: unknown) {
      setBannerAlert(`加入排除规则失败：${getErrorMessage(error, '更新排除规则失败')}`);
      throw error;
    }
  };

  const generateAiMerge = useCallback(async (conflict: Pick<ConflictItemDto, 'id' | 'relativePath'>, refresh = false) => {
    setAiSession({
      conflictId: conflict.id,
      relativePath: conflict.relativePath,
      status: 'merging',
      preview: null,
      suggestions: '',
      messages: [],
      error: null,
      isOpen: true,
    });

    try {
      const preview = await (refresh ? api.regenerateAiMerge(conflict.id) : api.previewAiMerge(conflict.id));
      const suggestions = preview.suggestions || '已自动完成双端差异智能合并，请审阅下方代码。';
      setAiSession((prev) => {
        if (!prev || prev.conflictId !== conflict.id) return prev;
        return {
          ...prev,
          status: 'ready',
          preview,
          suggestions,
          messages: [
            {
              id: 'init',
              role: 'assistant',
              content: suggestions,
              timestamp: Date.now(),
            },
          ],
        };
      });
    } catch (err: unknown) {
      const msg = getErrorMessage(err, '生成 AI 合并预览失败');
      setAiSession((prev) => {
        if (!prev || prev.conflictId !== conflict.id) return prev;
        return {
          ...prev,
          status: 'error',
          error: msg,
        };
      });
    }
  }, []);

  const enqueueAiMerges = (ids: string[]) => {
    if (!aiSession && aiMergeQueue.length === 0) setMergeResults({ applied: 0, skipped: 0, failed: 0 });
    setAiMergeQueue((queue) => [...new Set([
      ...queue,
      ...ids.filter((id) => id !== aiSession?.conflictId),
    ])]);
  };

  useEffect(() => {
    if (aiSession || aiMergeQueue.length === 0) return;
    const id = aiMergeQueue[0];
    const conflict = conflicts.find((item) => item.id === id && item.status === 'UNRESOLVED');
    setAiMergeQueue((queue) => queue.filter((item) => item !== id));
    if (conflict?.hasLocalVersion && conflict.hasRemoteVersion) void generateAiMerge(conflict);
    else setMergeResults((result) => ({ ...result, skipped: result.skipped + 1 }));
  }, [aiMergeQueue, aiSession, conflicts, generateAiMerge]);

  const refineAiMerge = async (instruction: string, currentContent?: string) => {
    if (aiSession?.status !== 'ready' || !aiSession.preview || aiOperationInFlight.current) return;
    aiOperationInFlight.current = true;
    const conflictId = aiSession.conflictId;
    const previewId = aiSession.preview.previewId;
    const userMsg: AiMergeMessage = {
      id: `u-${Date.now()}`,
      role: 'user',
      content: instruction,
      timestamp: Date.now(),
    };

    setAiSession((prev) => {
      if (!prev || prev.conflictId !== conflictId || prev.preview?.previewId !== previewId) return prev;
      return {
        ...prev,
        status: 'merging',
        error: null,
        messages: [...prev.messages, userMsg],
      };
    });

    try {
      const updatedPreview = await api.refineAiMerge({
        conflictId,
        previewId,
        instruction,
        currentContent,
      });

      const assistantMsg: AiMergeMessage = {
        id: `a-${Date.now()}`,
        role: 'assistant',
        content: updatedPreview.suggestions || `已根据指令「${instruction}」调整合并结果。`,
        timestamp: Date.now(),
      };

      setAiSession((prev) => {
        if (!prev || prev.conflictId !== conflictId || prev.preview?.previewId !== previewId) return prev;
        return {
          ...prev,
          status: 'ready',
          preview: updatedPreview,
          suggestions: updatedPreview.suggestions || prev.suggestions,
          messages: [...prev.messages, assistantMsg],
        };
      });
    } catch (err: unknown) {
      const msg = getErrorMessage(err, 'AI 调整合并内容失败');
      setAiSession((prev) => {
        if (!prev || prev.conflictId !== conflictId || prev.preview?.previewId !== previewId) return prev;
        return {
          ...prev,
          status: needsFreshMerge(msg) ? 'error' : 'ready',
          error: `调整失败: ${msg}`,
        };
      });
    } finally {
      aiOperationInFlight.current = false;
    }
  };

  const applyAiMerge = async (finalContent?: string) => {
    if (aiSession?.status !== 'ready' || !aiSession.preview || aiOperationInFlight.current) return;
    aiOperationInFlight.current = true;
    const { conflictId, preview } = aiSession;
    setAiSession((prev) => (prev?.conflictId === conflictId && prev.preview?.previewId === preview.previewId ? { ...prev, status: 'applying' } : prev));
    try {
      let activePreviewId = preview.previewId;
      if (finalContent !== undefined && finalContent !== preview.mergedContent) {
        // Direct save of manual user edits into preview without re-invoking the LLM
        const refined = await api.refineAiMerge({
          conflictId,
          previewId: preview.previewId,
          instruction: '__DIRECT_USER_EDIT__',
          currentContent: finalContent,
        });
        activePreviewId = refined.previewId;
      }
      const result = await api.applyAiMerge(conflictId, activePreviewId);
      if (!result.success) throw new Error(result.message);
      setMergeResults((counts) => ({ ...counts, applied: counts.applied + 1 }));
      setBannerAlert(result.message);
      setTimeout(() => setBannerAlert(null), 7000);
      await refreshAll();
      setAiSession((prev) => (prev?.conflictId === conflictId && prev.preview?.previewId === preview.previewId ? null : prev));
    } catch (err: unknown) {
      const msg = getErrorMessage(err, '写入本地与 WebDAV 失败');
      setAiSession((prev) => (prev?.conflictId === conflictId && prev.preview?.previewId === preview.previewId
        ? { ...prev, status: needsFreshMerge(msg) ? 'error' : 'ready', error: msg } : prev));
    } finally {
      aiOperationInFlight.current = false;
    }
  };

  const setAiSessionOpen = (isOpen: boolean) => {
    setAiSession((prev) => (prev ? { ...prev, isOpen } : null));
  };

  const cancelAiMerge = () => {
    if (!aiSession || aiSession.status === 'merging' || aiSession.status === 'applying') return;
    const key = aiSession.status === 'error' && !aiMergeNotNeeded(aiSession.error) ? 'failed' : 'skipped';
    setMergeResults((counts) => ({ ...counts, [key]: counts[key] + 1 }));
    setAiSession(null);
  };

  const regenerateAiMerge = async () => {
    if (aiSession?.status !== 'error') return;
    await generateAiMerge({ id: aiSession.conflictId, relativePath: aiSession.relativePath }, needsFreshMerge(aiSession.error));
  };

  const handlePreviewAiMerge = async (conflictId: string): Promise<AiMergePreviewDto> => {
    return api.previewAiMerge(conflictId);
  };

  const handleApplyAiMerge = async (conflictId: string, previewId: string) => {
    const result = await api.applyAiMerge(conflictId, previewId);
    setBannerAlert(result.message);
    setTimeout(() => setBannerAlert(null), 7000);
    await refreshAll();
  };

  const openProjectDetail = (rootId: string) => {
    setSelectedProjectId(rootId);
    setCurrentNav('project_detail');
  };

  return {
    theme,
    toggleTheme,
    currentNav,
    setCurrentNav,
    selectedProjectId,
    setSelectedProjectId,
    openProjectDetail,
    roots,
    accounts,
    conflicts,
    tasks,
    history,
    deviceName,
    isWizardOpen,
    setIsWizardOpen,
    loading,
    bannerAlert,
    setBannerAlert,
    refreshAll,
    handleSyncNow,
    handlePauseSync,
    handleResumeSync,
    handleEnableSync,
    handleRetryTask,
    handleCancelTask,
    handleResolveConflict,
    handleExcludeConflictFile,
    handlePreviewAiMerge,
    handleApplyAiMerge,
    aiSession,
    aiMergeQueue,
    mergeResults,
    regenerateAiMerge,
    enqueueAiMerges,
    clearAiMergeQueue: () => {
      setMergeResults((counts) => ({ ...counts, skipped: counts.skipped + aiMergeQueue.length }));
      setAiMergeQueue([]);
    },
    refineAiMerge,
    applyAiMerge,
    setAiSessionOpen,
    cancelAiMerge,
  };
}
