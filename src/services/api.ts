import type {
  SyncRootDto,
  SyncRuleDto,
  WebDavAccountDto,
  ConflictItemDto,
  ConflictResolution,
  TaskDto,
  HistoryItemDto,
  SyncFilePageDto,
  HistoryCleanupDto,
  InitialSyncPreviewDto,
  WebDavCapabilities,
  CreateWebDavAccountInput,
  AppSettingsDto,
  RemoteCleanupInventory,
  RemoteCleanupItem,
  RemoteCleanupResult,
  LocalBackupRoot,
  LocalBackupSelection,
  LocalBackupInventory,
  LocalBackupResult,
  RemoteEntryDto,
  RuleImpactDto,
  AiSettingsDto,
  SaveAiSettingsInput,
  AiConnectionTestDto,
  AiMergePreviewDto,
  RefineAiMergeInput,
  SyncAction,
} from '../types/dto';
const getMockEngine = async () => (await import('./mockEngine')).mockEngine;

export interface HistoryFilters {
  action?: SyncAction;
  status?: HistoryItemDto['status'];
  before?: { timestamp: number; id: string };
}

// Check if running in real Tauri window
const isTauriEnv = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

let mockAiSettings: AiSettingsDto = {
  useCodexForMerge: false,
  codexModel: '',
  endpoint: 'https://api.openai.com/v1',
  model: 'gpt-4o-mini',
  hasApiKey: false,
  configured: true,
  mergePrompt: '合并本地与远端修改，保留双方意图；不要引入新事实、删除无关内容或改变文件格式。',
};

let mockAppSettings: AppSettingsDto = {
  deviceId: 'browser-preview', deviceName: 'ProjectSync Device',
  pollIntervalSeconds: 60, debounceMs: 1200, autoStart: false,
  startMinimized: false, retryLimit: 5, ignoreRemoteDeleteWarnings: false,
};

export const api = {
  isTauri: isTauriEnv,

  async notifyNetworkOnline(): Promise<void> {
    if (!isTauriEnv) return;
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('notify_network_online');
  },

  async previewHistoryCleanup(days: number): Promise<HistoryCleanupDto> {
    if (!isTauriEnv) return { before: Date.now() - days * 86_400_000, history: 0, tasks: 0 };
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('preview_history_cleanup', { days });
  },

  async cleanHistoryRecords(before: number, history: boolean, tasks: boolean): Promise<HistoryCleanupDto> {
    if (!isTauriEnv) return { before, history: 0, tasks: 0 };
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('clean_history_records', { before, history, tasks });
  },

  async listSyncRoots(): Promise<SyncRootDto[]> {
    if (isTauriEnv) {
      const { invoke } = await import('@tauri-apps/api/core');
      return invoke('list_sync_roots');
    }
    return (await getMockEngine()).listSyncRoots();
  },

  async confirmInitialSync(rootId: string): Promise<void> {
    if (isTauriEnv) {
      const { invoke } = await import('@tauri-apps/api/core');
      await invoke('confirm_initial_sync', { rootId });
      return;
    }
    return;
  },

  async syncNow(rootId: string): Promise<void> {
    if (isTauriEnv) {
      const { invoke } = await import('@tauri-apps/api/core');
      return invoke('sync_now', { rootId });
    }
    return (await getMockEngine()).syncNow(rootId);
  },

  async pauseSync(rootId: string): Promise<void> {
    if (isTauriEnv) {
      const { invoke } = await import('@tauri-apps/api/core');
      return invoke('pause_sync', { rootId });
    }
    return (await getMockEngine()).pauseSync(rootId);
  },

  async resumeSync(rootId: string): Promise<void> {
    if (isTauriEnv) {
      const { invoke } = await import('@tauri-apps/api/core');
      return invoke('resume_sync', { rootId });
    }
    return (await getMockEngine()).resumeSync(rootId);
  },

  async listConflicts(): Promise<ConflictItemDto[]> {
    if (isTauriEnv) {
      const { invoke } = await import('@tauri-apps/api/core');
      return invoke('list_conflicts');
    }
    return (await getMockEngine()).listConflicts();
  },

  async resolveConflict(conflictId: string, resolution: ConflictResolution): Promise<{ success: boolean; message: string }> {
    if (isTauriEnv) {
      const { invoke } = await import('@tauri-apps/api/core');
      return invoke('resolve_conflict', { conflictId, resolution });
    }
    return (await getMockEngine()).resolveConflict(conflictId, resolution);
  },

  async excludeConflictFile(conflictId: string): Promise<{ success: boolean; message: string }> {
    if (isTauriEnv) {
      const { invoke } = await import('@tauri-apps/api/core');
      return invoke('exclude_conflict_file', { conflictId });
    }
    return (await getMockEngine()).excludeConflictFile(conflictId);
  },

  async listWebDavAccounts(): Promise<WebDavAccountDto[]> {
    if (isTauriEnv) {
      const { invoke } = await import('@tauri-apps/api/core');
      return invoke('list_webdav_accounts');
    }
    return (await getMockEngine()).listWebDavAccounts();
  },

  async testWebDavConnection(url: string, username: string, password: string, tlsVerify = true): Promise<WebDavCapabilities> {
    if (isTauriEnv) {
      const { invoke } = await import('@tauri-apps/api/core');
      return invoke('test_webdav_connection', { url, username, password, tlsVerify });
    }
    return (await getMockEngine()).testWebDavConnection(url, username, password, tlsVerify);
  },

  async createWebDavAccount(account: CreateWebDavAccountInput): Promise<WebDavAccountDto> {
    if (isTauriEnv) {
      const { invoke } = await import('@tauri-apps/api/core');
      return invoke('create_webdav_account', { account });
    }
    return (await getMockEngine()).createWebDavAccount(account);
  },

  async reprobeWebDavAccount(accountId: string): Promise<WebDavCapabilities> {
    if (isTauriEnv) {
      const { invoke } = await import('@tauri-apps/api/core');
      return invoke('reprobe_webdav_account', { accountId });
    }
    return (await getMockEngine()).reprobeWebDavAccount(accountId);
  },

  async previewInitialSync(accountId: string, localPath: string, remotePath: string, rules: SyncRuleDto[], excludeGitTracked: boolean): Promise<InitialSyncPreviewDto> {
    if (isTauriEnv) {
      const { invoke } = await import('@tauri-apps/api/core');
      return invoke('preview_initial_sync', { accountId, localPath, remotePath, rules, excludeGitTracked });
    }
    return (await getMockEngine()).previewInitialSync(accountId, localPath, remotePath, rules, excludeGitTracked);
  },

  async createSyncRoot(data: {
    name: string;
    accountId: string;
    localPath: string;
    remotePath: string;
    rules: SyncRuleDto[];
    excludeGitTracked: boolean;
  }): Promise<SyncRootDto> {
    if (isTauriEnv) {
      const { invoke } = await import('@tauri-apps/api/core');
      return invoke('create_sync_root', { data });
    }
    return (await getMockEngine()).createSyncRoot(data);
  },

  async getSyncRules(rootId: string): Promise<SyncRuleDto[]> {
    if (isTauriEnv) {
      const { invoke } = await import('@tauri-apps/api/core');
      return invoke('get_sync_rules', { rootId });
    }
    return (await getMockEngine()).getSyncRules(rootId);
  },

  async replaceSyncRules(rootId: string, newRules: SyncRuleDto[]): Promise<void> {
    if (isTauriEnv) {
      const { invoke } = await import('@tauri-apps/api/core');
      return invoke('replace_sync_rules', { rootId, rules: newRules });
    }
    return (await getMockEngine()).replaceSyncRules(rootId, newRules);
  },

  async getFiles(rootId: string, limit = 100, offset = 0): Promise<SyncFilePageDto> {
    if (isTauriEnv) {
      const { invoke } = await import('@tauri-apps/api/core');
      return invoke('list_files', { rootId, limit, offset });
    }
    const files = await (await getMockEngine()).getFiles(rootId);
    return { items: files.slice(offset, offset + limit), total: files.length };
  },

  async getPendingTasks(): Promise<TaskDto[]> {
    if (isTauriEnv) {
      const { invoke } = await import('@tauri-apps/api/core');
      return invoke('get_pending_tasks');
    }
    return (await getMockEngine()).getPendingTasks(mockAppSettings.ignoreRemoteDeleteWarnings);
  },

  async handleRetainedRemoteFile(taskId: string, restore: boolean): Promise<void> {
    if (isTauriEnv) {
      const { invoke } = await import('@tauri-apps/api/core');
      return invoke('handle_retained_remote_file', { taskId, restore });
    }
    return (await getMockEngine()).handleRetainedRemoteFile(taskId, restore);
  },

  async querySyncHistory(keyword = '', limit = 50, rootId?: string, offset = 0, filters: HistoryFilters = {}): Promise<HistoryItemDto[]> {
    if (isTauriEnv) {
      const { invoke } = await import('@tauri-apps/api/core');
      return invoke('query_sync_history', {
        keyword, rootId: rootId ?? null, limit, offset,
        action: filters.action ?? null, status: filters.status ?? null,
        beforeTimestamp: filters.before?.timestamp ?? null, beforeId: filters.before?.id ?? null,
      });
    }
    return (await getMockEngine()).querySyncHistory(keyword, limit, rootId, offset, filters);
  },

  async updateWebDavAccount(accountId: string, account: { name: string; url: string; username: string; password?: string; tlsVerify: boolean }): Promise<WebDavAccountDto> {
    if (!isTauriEnv) throw new Error('WebDAV account editing is available in the desktop app.');
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('update_webdav_account', { accountId, account });
  },

  async deleteWebDavAccount(accountId: string): Promise<void> {
    if (!isTauriEnv) throw new Error('WebDAV account management is available in the desktop app.');
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('delete_webdav_account', { accountId });
  },

  async browseRemoteDirectory(accountId: string, path: string): Promise<RemoteEntryDto[]> {
    if (!isTauriEnv) return [];
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('browse_remote_directory', { accountId, path });
  },

  async updateSyncRoot(rootId: string, data: { name: string; pollIntervalSeconds: number; debounceMs: number; excludeGitTracked: boolean }): Promise<void> {
    if (isTauriEnv) {
      const { invoke } = await import('@tauri-apps/api/core');
      return invoke('update_sync_root', { rootId, data });
    }
    return (await getMockEngine()).updateSyncRoot(rootId, data);
  },

  async deleteSyncRoot(rootId: string): Promise<void> {
    if (!isTauriEnv) return;
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('delete_sync_root', { rootId });
  },

  async enableSyncRoot(rootId: string): Promise<void> {
    if (!isTauriEnv) return;
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('enable_sync_root', { rootId });
  },

  async disableSyncRoot(rootId: string): Promise<void> {
    if (!isTauriEnv) return;
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('disable_sync_root', { rootId });
  },

  async getSyncStatus(rootId: string) {
    if (!isTauriEnv) return null;
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('get_sync_status', { rootId });
  },

  async retryFailedTask(taskId: string) {
    if (!isTauriEnv) return null;
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('retry_failed_task', { taskId });
  },

  async cancelSyncTask(taskId: string) {
    if (!isTauriEnv) return null;
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('cancel_sync_task', { taskId });
  },

  async previewRuleImpact(rootId: string, rules: SyncRuleDto[]): Promise<RuleImpactDto> {
    if (!isTauriEnv) return { newlyIncluded: [], newlyExcluded: [], unchanged: 0 };
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke<RuleImpactDto>('preview_rule_impact', { rootId, rules });
  },

  async checkLocalDirectory(path: string): Promise<boolean> {
    if (!isTauriEnv) return false;
    const { invoke } = await import('@tauri-apps/api/core');
    await invoke('check_local_directory', { path });
    return true;
  },

  async explainSyncRule(path: string, rules: SyncRuleDto[], localPath?: string, excludeGitTracked?: boolean): Promise<string> {
    if (!isTauriEnv) {
      if (excludeGitTracked) return '浏览器预览无法读取 Git 跟踪状态，请在桌面版诊断。';
      const normalizedPath = path.trim().replace(/\\/g, '/').replace(/^\/+/, '');
      if (!normalizedPath) return '请输入有效的文件相对路径。';

      if (normalizedPath.split('/').some(p => p.toLowerCase() === '.projectsync')) {
        return 'ProjectSync 内部元数据目录不会同步。';
      }

      const enabledRules = rules.filter((r) => r.enabled);
      const excludeRules = enabledRules.filter((r) => r.ruleType === 'EXCLUDE');
      const includeRules = enabledRules.filter((r) => r.ruleType === 'INCLUDE');

      const matchGlob = (pat: string, targetStr: string) => {
        let p = pat.trim().replace(/\\/g, '/');
        const special = ['.', '+', '^', '$', '(', ')', '{', '}', '|', '[', ']'];
        for (const char of special) {
          p = p.split(char).join('\\' + char);
        }
        p = p.split('**').join('.*');
        p = p.split('*').join('[^/]*');
        p = p.split('?').join('.');
        try {
          const reg = new RegExp('^' + p + '$', 'i');
          return reg.test(targetStr) || reg.test('/' + targetStr) || new RegExp(p, 'i').test(targetStr);
        } catch {
          return false;
        }
      };

      for (const rule of excludeRules) {
        if (matchGlob(rule.pattern, normalizedPath)) {
          return `文件将被【排除】：命中排除规则「${rule.pattern}」（排除规则优先判定）。`;
        }
      }

      if (includeRules.length > 0) {
        const matched = includeRules.find((rule) => matchGlob(rule.pattern, normalizedPath));
        if (matched) {
          return `文件将被【同步】：命中包含规则「${matched.pattern}」。`;
        }
        return `文件将被【忽略】：已开启白名单过滤（${includeRules.length} 条包含规则），该路径未命中任何包含规则。`;
      }

      return '文件将被【同步】：未命中任何排除规则，且未限制包含范围。';
    }
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke<string>('explain_sync_rule', { path, rules, localPath, excludeGitTracked });
  },

  async pickLocalDirectory(): Promise<string | null> {
    if (!isTauriEnv) return null;
    const { open } = await import('@tauri-apps/plugin-dialog');
    const selected = await open({ directory: true, multiple: false, title: '选择本地项目目录' });
    return typeof selected === 'string' ? selected : null;
  },

  async getConflictDetail(conflictId: string): Promise<ConflictItemDto> {
    if (!isTauriEnv) {
      const item = (await getMockEngine()).conflicts.find((conflict) => conflict.id === conflictId);
      if (!item) throw new Error('Conflict not found.');
      return item;
    }
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('get_conflict_detail', { conflictId });
  },

  async exportDiagnostics(destination: string): Promise<void> {
    if (!isTauriEnv) throw new Error('Diagnostic export is available in the desktop app.');
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('export_diagnostics', { destination });
  },

  async backupDatabase(destination: string): Promise<number> {
    if (!isTauriEnv) throw new Error('Database backup is available in the desktop app.');
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke<number>('backup_database', { destination });
  },

  async getAppSettings(): Promise<AppSettingsDto | null> {
    if (!isTauriEnv) return { ...mockAppSettings };
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('get_app_settings');
  },

  async updateAppSettings(settings: Record<string, unknown>): Promise<void> {
    if (!isTauriEnv) {
      mockAppSettings = { ...mockAppSettings, ...settings };
      return;
    }
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('update_app_settings', { settings });
  },

  async listRemoteCleanup(rootId: string): Promise<RemoteCleanupInventory> {
    if (!isTauriEnv) return { files: [], truncated: false, canAttemptCleanup: false };
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('list_remote_cleanup', { rootId });
  },

  async cleanRemoteBackups(rootId: string, items: RemoteCleanupItem[]): Promise<RemoteCleanupResult> {
    if (!isTauriEnv) throw new Error('远端清理仅在桌面版可用');
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('clean_remote_backups', { rootId, items });
  },

  async listLocalBackupRoots(): Promise<LocalBackupRoot[]> {
    if (!isTauriEnv) return [];
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('list_local_backup_roots');
  },

  async listLocalBackups(rootId: string, offset: number): Promise<LocalBackupInventory> {
    if (!isTauriEnv) return { files: [], truncated: false };
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('list_local_backups', { rootId, offset });
  },

  async cleanLocalBackups(rootId: string, items: LocalBackupSelection[]): Promise<LocalBackupResult> {
    if (!isTauriEnv) throw new Error('本地备份清理仅在桌面版可用');
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('clean_local_backups', { rootId, items });
  },

  async getAiSettings(): Promise<AiSettingsDto> {
    if (!isTauriEnv) return { ...mockAiSettings };
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke<AiSettingsDto>('get_ai_settings');
  },

  async saveAiSettings(settings: SaveAiSettingsInput): Promise<AiSettingsDto> {
    if (!isTauriEnv) {
      mockAiSettings = {
        useCodexForMerge: settings.useCodexForMerge,
        codexModel: settings.codexModel.trim(),
        endpoint: settings.endpoint.trim(),
        model: settings.model.trim(),
        hasApiKey: settings.clearApiKey ? false : Boolean(settings.apiKey?.trim()) || mockAiSettings.hasApiKey,
        configured: Boolean(settings.endpoint.trim() && settings.model.trim()),
        mergePrompt: settings.mergePrompt.trim(),
      };
      return { ...mockAiSettings };
    }
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke<AiSettingsDto>('save_ai_settings', { settings });
  },

  async testAiSettings(input?: { endpoint: string; model: string; apiKey?: string; useCodexForMerge?: boolean; codexModel?: string }): Promise<AiConnectionTestDto> {
    if (!isTauriEnv && input?.useCodexForMerge) throw new Error('请在桌面版测试 Codex CLI。');
    if (!isTauriEnv) return { message: '连接成功，模型返回：OK', model: input?.model || mockAiSettings.model, latencyMs: 320 };
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke<AiConnectionTestDto>('test_ai_settings', { input });
  },

  async listCodexModels(): Promise<{ model: string; displayName: string }[]> {
    if (!isTauriEnv) throw new Error('请在桌面版拉取 Codex CLI 模型。');
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('list_codex_models');
  },

  async listAiModels(endpoint: string, apiKey?: string): Promise<string[]> {
    if (!isTauriEnv) {
      return ['gpt-4.1', 'gpt-4.1-mini', 'gpt-4o', 'gpt-4o-mini'];
    }
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke<string[]>('list_ai_models', {
      input: { endpoint, apiKey: apiKey || undefined },
    });
  },

  async listAiScopePaths(localPath: string): Promise<string[]> {
    if (!isTauriEnv) return ['README.md', 'package.json', 'docs/overview.md', 'src/main.tsx'];
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke<string[]>('list_ai_scope_paths', { localPath });
  },

  async suggestAiScope(instruction: string, paths: string[]): Promise<SyncRuleDto[]> {
    if (!isTauriEnv) {
      return [
        { id: -1, ruleType: 'INCLUDE', pattern: '**/*.md', enabled: true, priority: 10 },
        { id: -2, ruleType: 'INCLUDE', pattern: '**/docs/**', enabled: true, priority: 20 },
        { id: -3, ruleType: 'EXCLUDE', pattern: '**/node_modules/**', enabled: true, priority: 30 },
      ];
    }
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke<SyncRuleDto[]>('suggest_ai_scope', { input: { instruction, paths } });
  },

  async previewAiMerge(conflictId: string): Promise<AiMergePreviewDto> {
    if (!isTauriEnv) {
      return {
        previewId: '00000000-0000-4000-8000-000000000001',
        conflictId,
        relativePath: 'docs/merge-preview.md',
        mergedContent: '# 合并预览\n\n本地与远端内容已合并。',
        localContent: '# 本地版本\n\n这里显示本地冲突文件原文。',
        remoteContent: '# 远端版本\n\n这里显示 WebDAV 上的冲突文件原文。',
        suggestions: '检测到本地新增了部分实现逻辑，远端更新了配置说明。已合并双方有效变更，请审阅下方的代码或在右侧发送指令继续微调。',
        localSize: 1024,
        remoteSize: 1280,
        model: mockAiSettings.model,
        createdAt: Date.now(),
        expiresAt: Date.now() + 7_200_000,
      };
    }
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke<AiMergePreviewDto>('preview_ai_merge', { conflictId });
  },

  async refineAiMerge(input: RefineAiMergeInput): Promise<AiMergePreviewDto> {
    if (!isTauriEnv) {
      return {
        previewId: input.previewId,
        conflictId: input.conflictId,
        relativePath: 'docs/merge-preview.md',
        mergedContent: (input.currentContent || '# 合并预览\n\n本地与远端内容已合并。') + `\n\n// [AI Agent 修改记录]: 已按指令「${input.instruction}」调整`,
        localContent: '# 本地版本\n\n这里显示本地冲突文件原文。',
        remoteContent: '# 远端版本\n\n这里显示 WebDAV 上的冲突文件原文。',
        suggestions: `已根据您的指令「${input.instruction}」对合并内容进行修改，请继续审阅。如需进一步微调可继续输入。`,
        localSize: 1024,
        remoteSize: 1280,
        model: mockAiSettings.model,
        createdAt: Date.now(),
        expiresAt: Date.now() + 7_200_000,
      };
    }
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke<AiMergePreviewDto>('refine_ai_merge', { input });
  },

  async regenerateAiMerge(conflictId: string): Promise<AiMergePreviewDto> {
    if (!isTauriEnv) return this.previewAiMerge(conflictId);
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('regenerate_ai_merge', { conflictId });
  },

  async applyAiMerge(conflictId: string, previewId: string): Promise<{ success: boolean; message: string }> {
    if (!isTauriEnv) return { success: true, message: 'AI 合并已写入本地与 WebDAV；合并前两版已备份。' };
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke('apply_ai_merge', { conflictId, previewId });
  },
};
