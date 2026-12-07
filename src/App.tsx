import { lazy, Suspense, useState } from 'react';
import { DiscoveredProject } from './types/dto';
import { useSyncStore } from './stores/syncStore';
import { CommandRail } from './components/shell/CommandRail';
import { TopHeader } from './components/shell/TopHeader';
import { OverviewDashboard } from './features/overview/OverviewDashboard';
import { useAppUpdates } from './features/settings/useAppUpdates';

const ProjectDetailView = lazy(() => import('./features/projects/ProjectDetailView').then((module) => ({ default: module.ProjectDetailView })));
const ConflictCenter = lazy(() => import('./features/conflicts/ConflictCenter').then((module) => ({ default: module.ConflictCenter })));
const WebDavManager = lazy(() => import('./features/webdav/WebDavManager').then((module) => ({ default: module.WebDavManager })));
const SyncHistoryView = lazy(() => import('./features/history/SyncHistoryView').then((module) => ({ default: module.SyncHistoryView })));
const SettingsView = lazy(() => import('./features/settings/SettingsView').then((module) => ({ default: module.SettingsView })));
const AddProjectWizard = lazy(() => import('./features/wizard/AddProjectWizard').then((module) => ({ default: module.AddProjectWizard })));
const ProjectManagementView = lazy(() => import('./features/projects/ProjectManagementView').then((module) => ({ default: module.ProjectManagementView })));
const AiSettingsView = lazy(() => import('./features/ai/AiSettingsView').then((module) => ({ default: module.AiSettingsView })));
const AiMergeModal = lazy(() => import('./features/ai/AiMergeModal').then((module) => ({ default: module.AiMergeModal })));

function LoadingView() {
  return <div role="status" className="flex h-full items-center justify-center text-xs text-slate-600 dark:text-slate-300">正在加载…</div>;
}

function LoadingDialog() {
  return <div role="status" className="fixed inset-0 z-[100] flex items-center justify-center bg-slate-900/40 text-sm text-white">正在加载…</div>;
}

export function App() {
  const updates = useAppUpdates();
  const {
    theme,
    toggleTheme,
    currentNav,
    setCurrentNav,
    selectedProjectId,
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
    refreshAll,
    handleSyncNow,
    handlePauseSync,
    handleResumeSync,
    handleEnableSync,
    handleRetryTask,
    handleCancelTask,
    handleResolveConflict,
    handleExcludeConflictFile,
    aiSession,
    aiMergeQueue,
    mergeResults,
    regenerateAiMerge,
    enqueueAiMerges,
    clearAiMergeQueue,
    refineAiMerge,
    applyAiMerge,
    setAiSessionOpen,
    cancelAiMerge,
  } = useSyncStore();

  const [remoteProject, setRemoteProject] = useState<DiscoveredProject | null>(null);
  const handleSyncAll = () => {
    roots.filter((r) => r.enabled && r.status !== 'PAUSED').forEach((r) => handleSyncNow(r.id));
  };

  const handlePauseAll = () => {
    roots.filter((r) => r.enabled && r.status !== 'PAUSED').forEach((r) => handlePauseSync(r.id));
  };

  const handleResumeAll = () => {
    roots.filter((r) => r.enabled && r.status === 'PAUSED').forEach((r) => handleResumeSync(r.id));
  };

  const navTitles = {
    overview: '工作区总览看板',
    projects: '项目管理',
    project_detail: '项目详情与控制台',
    webdav: 'WebDAV 远端节点管理',
    conflicts: '冲突拦截与版本裁决',
    history: '全量同步审计日志',
    ai: 'AI 服务与冲突合并',
    settings: '系统配置与引擎参数',
  };

  return (
    <div className="app-shell flex h-screen w-screen overflow-hidden text-slate-800 dark:text-slate-100">
      {/* Command Rail */}
      <CommandRail
        currentNav={currentNav}
        onNavigate={(nav) => setCurrentNav(nav)}
        roots={roots}
        conflicts={conflicts}
        accounts={accounts}
        deviceName={deviceName}
        version={updates.snapshot?.currentVersion}
        onOpenWizard={() => setIsWizardOpen(true)}
      />

      {/* Main Workspace Frame */}
      <div className="flex-1 flex flex-col min-w-0 overflow-hidden">
        {/* Top Header */}
        <TopHeader
          title={navTitles[currentNav] || 'ProjectSync'}
          roots={roots}
          accounts={accounts}
          theme={theme}
          onToggleTheme={toggleTheme}
          onSyncAll={handleSyncAll}
          onPauseAll={handlePauseAll}
          onResumeAll={handleResumeAll}
          bannerAlert={bannerAlert}
          aiSession={aiSession}
          onOpenAiMerge={() => {
            setCurrentNav('conflicts');
            setAiSessionOpen(true);
          }}
        />

        {currentNav !== 'settings' && updates.snapshot?.automatic && updates.snapshot.result.status === 'available' && (
          <div role="status" className="mx-6 mt-3 flex items-center justify-between gap-3 rounded-xl border border-indigo-200 bg-indigo-50 px-3 py-2 text-xs text-indigo-800 dark:border-indigo-800 dark:bg-indigo-950 dark:text-indigo-200">
            <span>ProjectSync {updates.snapshot.result.version} 可下载</span>
            <button type="button" className="font-medium underline underline-offset-2" onClick={() => setCurrentNav('settings')}>
              查看更新
            </button>
          </div>
        )}

        {/* Scrollable View Container */}
        <main className="flex-1 overflow-y-auto p-6 bg-transparent">
          {loading ? (
            <div className="h-full flex items-center justify-center font-mono text-xs text-slate-500">
              <div className="flex items-center gap-2">
                <span className="w-3.5 h-3.5 border-2 border-indigo-600 border-t-transparent rounded-full animate-spin" />
                正在加载本地 SQLite 状态与调度任务队列...
              </div>
            </div>
          ) : (
            <Suspense fallback={<LoadingView />}>
              {currentNav === 'overview' && (
                <OverviewDashboard
                  roots={roots}
                  conflicts={conflicts}
                  accounts={accounts}
                  tasks={tasks}
                  onNavigate={(nav) => setCurrentNav(nav)}
                  onOpenDetail={openProjectDetail}
                  onOpenWizard={() => setIsWizardOpen(true)}
                  onSyncNow={handleSyncNow}
                  onPause={handlePauseSync}
                  onResume={handleResumeSync}
                  onEnable={handleEnableSync}
                  onRetryTask={handleRetryTask}
                  onRefresh={refreshAll}
                  onCancelTask={handleCancelTask}
                />
              )}

              {currentNav === 'projects' && (
                <ProjectManagementView
                  roots={roots}
                  accounts={accounts}
                  onBindRemote={(project) => { setRemoteProject(project); setIsWizardOpen(true); }}
                  onOpenDetail={openProjectDetail}
                  onOpenWizard={() => { setRemoteProject(null); setIsWizardOpen(true); }}
                  onSyncNow={handleSyncNow}
                  onPause={handlePauseSync}
                  onResume={handleResumeSync}
                  onEnable={handleEnableSync}
                />
              )}

              {currentNav === 'project_detail' && selectedProjectId && (
                <ProjectDetailView
                  rootId={selectedProjectId}
                  roots={roots}
                  onBack={() => setCurrentNav('overview')}
                  onSyncNow={handleSyncNow}
                  onPause={handlePauseSync}
                  onResume={handleResumeSync}
                  onRefresh={refreshAll}
                />
              )}

              {currentNav === 'conflicts' && (
                <ConflictCenter
                  conflicts={conflicts}
                  roots={roots}
                  accounts={accounts}
                  onResolve={handleResolveConflict}
                  onExcludeFile={handleExcludeConflictFile}
                  aiSession={aiSession}
                  aiMergeQueue={aiMergeQueue}
                  mergeResults={mergeResults}
                  onEnqueueAiMerges={enqueueAiMerges}
                  onClearAiMergeQueue={clearAiMergeQueue}
                  onOpenAiMergeModal={() => setAiSessionOpen(true)}
                  onOpenAiSettings={() => setCurrentNav('ai')}
                />
              )}

              {currentNav === 'webdav' && (
                <WebDavManager
                  accounts={accounts}
                  onRefresh={refreshAll}
                />
              )}

              {currentNav === 'history' && (
                <SyncHistoryView history={history} />
              )}

              {currentNav === 'ai' && <AiSettingsView />}

              {currentNav === 'settings' && <SettingsView roots={roots} onSaved={refreshAll} updates={updates} />}
            </Suspense>
          )}
        </main>
      </div>

      {/* 5-Step Project Wizard Modal */}
      <Suspense fallback={<LoadingDialog />}>
        {isWizardOpen && (
          <AddProjectWizard
            isOpen
            remoteProject={remoteProject}
            onClose={() => { setIsWizardOpen(false); setRemoteProject(null); }}
            accounts={accounts}
            onProjectCreated={refreshAll}
          />
        )}
      </Suspense>

      {/* Global AI Merge & Agent Workspace Modal */}
      <Suspense fallback={<LoadingDialog />}>
        {aiSession && <AiMergeModal
          key={aiSession.conflictId}
          session={aiSession}
          waitingCount={aiMergeQueue.length}
          completedCount={mergeResults.applied + mergeResults.skipped + mergeResults.failed}
          nextPath={conflicts.find((item) => item.id === aiMergeQueue[0])?.relativePath}
          onRegenerate={regenerateAiMerge}
          projectName={roots.find((r) => r.id === conflicts.find((c) => c.id === aiSession.conflictId)?.rootId)?.name || 'ProjectSync'}
          onRefine={refineAiMerge}
          onApply={applyAiMerge}
          onClose={() => setAiSessionOpen(false)}
          onCancel={cancelAiMerge}
          onOpenAiSettings={() => setCurrentNav('ai')}
        />}
      </Suspense>
    </div>
  );
}
export default App;
