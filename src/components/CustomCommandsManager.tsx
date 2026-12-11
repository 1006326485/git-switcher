import { useState, useEffect, useCallback, memo } from "react";
import { useTranslation } from "react-i18next";
import * as api from "../lib/tauri";
import { parseError, type CustomCommand, type ProjectDetail } from "../lib/types";
import { LoadingState } from "./ui/loading";

interface CustomCommandsManagerProps {
  onError?: (msg: string) => void;
}

export const CustomCommandsManager = memo(function CustomCommandsManager({
  onError,
}: CustomCommandsManagerProps) {
  const { t } = useTranslation();
  const [commands, setCommands] = useState<CustomCommand[]>([]);
  const [projects, setProjects] = useState<ProjectDetail[]>([]);
  const [loading, setLoading] = useState(true);
  const [name, setName] = useState("");
  const [command, setCommand] = useState("");
  const [shortcut, setShortcut] = useState("");
  const [projectPath, setProjectPath] = useState("");
  const [adding, setAdding] = useState(false);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const [data, projectList] = await Promise.all([
        api.listCustomCommands(),
        api.listProjects(),
      ]);
      setCommands(data);
      setProjects(projectList);
    } catch {
      onError?.(t("customCmd.loadError"));
    } finally {
      setLoading(false);
    }
  }, [onError, t]);

  useEffect(() => { load(); }, [load]);

  const projectName = useCallback(
    (path: string) => projects.find((p) => p.project.path === path)?.project.name ?? path,
    [projects]
  );

  const handleAdd = useCallback(async () => {
    if (!name.trim() || !command.trim()) return;
    setAdding(true);
    try {
      const cmd = await api.createCustomCommand(
        name.trim(),
        command.trim(),
        shortcut.trim() || undefined,
        projectPath || null,
      );
      setCommands((prev) => [...prev, cmd]);
      setName("");
      setCommand("");
      setShortcut("");
    } catch {
      onError?.(t("customCmd.createError"));
    } finally {
      setAdding(false);
    }
  }, [name, command, shortcut, projectPath, onError, t]);

  const handleDelete = useCallback(async (id: string) => {
    try {
      await api.deleteCustomCommand(id);
      setCommands((prev) => prev.filter((c) => c.id !== id));
    } catch (e) {
      // A declined native confirmation is a deliberate user decision, not an
      // error: the backend deletes nothing and the row stays in the list.
      if (/cancel/i.test(parseError(e))) return;
      onError?.(t("customCmd.deleteError"));
    }
  }, [onError, t]);

  return (
    <div className="space-y-4">
      <div>
        <h3 className="text-sm font-semibold text-gray-700 dark:text-gray-300 mb-2">
          {t("customCmd.title")}
        </h3>
        <p className="text-xs text-gray-500 dark:text-gray-400 mb-3">
          {t("customCmd.desc")}
        </p>
      </div>

      {/* Add form */}
      <div className="flex gap-2 items-end">
        <div className="flex-1">
          <label className="block text-xs font-medium text-gray-600 dark:text-gray-400 mb-1">{t("customCmd.nameLabel")}</label>
          <input
            type="text"
            value={name}
            onChange={(e) => setName(e.target.value)}
            placeholder={t("customCmd.namePlaceholder")}
            className="w-full px-2.5 py-1.5 rounded-lg border border-[var(--border-color)] bg-[var(--surface-2)] text-sm text-gray-900 dark:text-gray-100 placeholder-gray-400 focus:outline-none focus:ring-2 focus:ring-blue-500"
          />
        </div>
        <div className="flex-1">
          <label className="block text-xs font-medium text-gray-600 dark:text-gray-400 mb-1">{t("customCmd.commandLabel")}</label>
          <input
            type="text"
            value={command}
            onChange={(e) => setCommand(e.target.value)}
            placeholder="e.g., reset --soft HEAD~1"
            className="w-full px-2.5 py-1.5 rounded-lg border border-[var(--border-color)] bg-[var(--surface-2)] text-sm font-mono text-gray-900 dark:text-gray-100 placeholder-gray-400 focus:outline-none focus:ring-2 focus:ring-blue-500"
          />
        </div>
        <div className="w-36">
          <label className="block text-xs font-medium text-gray-600 dark:text-gray-400 mb-1">{t("customCmd.projectLabel")}</label>
          <select
            value={projectPath}
            onChange={(e) => setProjectPath(e.target.value)}
            className="w-full h-8 px-2 rounded-lg border border-[var(--border-color)] bg-[var(--surface-2)] text-sm text-gray-900 dark:text-gray-100 focus:outline-none focus:ring-2 focus:ring-blue-500"
          >
            <option value="">{t("customCmd.global")}</option>
            {projects.map((p) => (
              <option key={p.project.id} value={p.project.path}>
                {p.project.name}
              </option>
            ))}
          </select>
        </div>
        <div className="w-24">
          <label className="block text-xs font-medium text-gray-600 dark:text-gray-400 mb-1">{t("customCmd.shortcutLabel")}</label>
          <input
            type="text"
            value={shortcut}
            onChange={(e) => setShortcut(e.target.value)}
            placeholder="e.g., ⌘⇧R"
            className="w-full px-2.5 py-1.5 rounded-lg border border-[var(--border-color)] bg-[var(--surface-2)] text-sm text-gray-900 dark:text-gray-100 placeholder-gray-400 focus:outline-none focus:ring-2 focus:ring-blue-500"
          />
        </div>
        <button
          onClick={handleAdd}
          disabled={adding || !name.trim() || !command.trim()}
          className="h-8 px-3 rounded-lg bg-[var(--accent)] hover:bg-[var(--accent-hover)] text-white text-sm font-medium transition-colors disabled:opacity-50 shrink-0"
        >
          {adding ? t("common.working") : t("customCmd.add")}
        </button>
      </div>

      {/* Commands list */}
      {loading ? (
        <LoadingState variant="block" label={t("customCmd.loading")} />
      ) : commands.length === 0 ? (
        <p className="text-xs text-gray-400 dark:text-gray-500 text-center py-4">
          {t("customCmd.empty")}
        </p>
      ) : (
        <div className="space-y-1">
          {commands.map((cmd) => (
            <div
              key={cmd.id}
              className="flex items-center gap-3 px-3 py-2 rounded-lg hover:bg-gray-50 dark:hover:bg-gray-800/50 group"
            >
              <div className="flex-1 min-w-0">
                <span className="text-sm font-medium text-gray-700 dark:text-gray-300">{cmd.name}</span>
                <span className="ml-2 text-xs font-mono text-gray-500 dark:text-gray-400">{cmd.command}</span>
              </div>
              {cmd.shortcut && (
                <span className="text-xs text-gray-400 dark:text-gray-500 shrink-0">{cmd.shortcut}</span>
              )}
              <span className="text-xs text-gray-400 dark:text-gray-500 shrink-0">
                {cmd.project_path ? projectName(cmd.project_path) : t("customCmd.global")}
              </span>
              <button
                onClick={() => handleDelete(cmd.id)}
                className="opacity-0 group-hover:opacity-100 text-red-400 hover:text-red-600 transition-all shrink-0"
                title={t("customCmd.deleteTitle")}
              >
                <svg width="14" height="14" viewBox="0 0 16 16" fill="currentColor">
                  <path d="M3.72 3.72a.75.75 0 011.06 0L8 6.94l3.22-3.22a.75.75 0 111.06 1.06L9.06 8l3.22 3.22a.75.75 0 11-1.06 1.06L8 9.06l-3.22 3.22a.75.75 0 01-1.06-1.06L6.94 8 3.72 4.78a.75.75 0 010-1.06z" />
                </svg>
              </button>
            </div>
          ))}
        </div>
      )}
    </div>
  );
});

export default CustomCommandsManager;
