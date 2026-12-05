import { memo, useCallback, useEffect, useMemo, useState } from "react";
import type { TFunction } from "i18next";
import { useTranslation } from "react-i18next";
import { Modal } from "./ui/primitives";
import * as api from "../lib/tauri";
import { parseError, type TaskSnapshot, type TaskUsageRow } from "../lib/types";

interface TaskManagerDialogProps {
  open: boolean;
  onClose: () => void;
  onError?: (msg: string) => void;
}

type SortKey = "name" | "cpu" | "memory" | "processCount";

interface TaskGroup {
  key: string;
  title: string;
  rows: TaskUsageRow[];
  totalCpu: number;
  totalMemory: number;
  processCount: number;
  isSystem: boolean;
}

const POLL_MS = 2000;

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  const exp = Math.min(units.length - 1, Math.floor(Math.log(bytes) / Math.log(1024)));
  const value = bytes / Math.pow(1024, exp);
  return `${value >= 100 || exp === 0 ? Math.round(value) : value.toFixed(1)} ${units[exp]}`;
}

function formatCpu(cpu: number): string {
  if (!Number.isFinite(cpu) || cpu <= 0) return "0%";
  return `${cpu < 10 ? cpu.toFixed(1) : Math.round(cpu)}%`;
}

function formatIdle(idleMs: number | null, t: TFunction): string {
  if (idleMs == null) return "—";
  const secs = Math.floor(idleMs / 1000);
  if (secs < 60) return t("taskManager.idleSeconds", { count: secs });
  const mins = Math.floor(secs / 60);
  if (mins < 60) return t("taskManager.idleMinutes", { count: mins });
  const hours = Math.floor(mins / 60);
  if (hours < 24) return t("taskManager.idleHours", { count: hours });
  return t("taskManager.idleDays", { count: Math.floor(hours / 24) });
}

const KIND_ICON: Record<TaskUsageRow["kind"], string> = {
  terminal: "▣",
  app: "◈",
  webview: "▤",
};

export const TaskManagerDialog = memo(function TaskManagerDialog({ open, onClose, onError }: TaskManagerDialogProps) {
  const { t } = useTranslation();
  const [snap, setSnap] = useState<TaskSnapshot | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [sortKey, setSortKey] = useState<SortKey | null>(null);
  const [sortDir, setSortDir] = useState<"asc" | "desc">("desc");
  const [killing, setKilling] = useState<string | null>(null);
  // Collapsed group keys; every group starts expanded.
  const [collapsed, setCollapsed] = useState<Set<string>>(new Set());

  const displayName = useCallback(
    (row: TaskUsageRow) => row.title || t(`taskManager.kind.${row.kind}`),
    [t]
  );

  useEffect(() => {
    if (!open) return;
    let cancelled = false;
    const tick = () => {
      api
        .taskManagerSnapshot()
        .then((next) => {
          if (!cancelled) {
            setSnap(next);
            setLoadError(null);
          }
        })
        .catch((e) => {
          if (!cancelled) setLoadError(parseError(e));
        });
    };
    tick();
    const id = window.setInterval(tick, POLL_MS);
    return () => {
      cancelled = true;
      window.clearInterval(id);
    };
  }, [open]);

  const toggleSort = useCallback((key: SortKey) => {
    setSortKey((prev) => {
      if (prev === key) {
        setSortDir((dir) => (dir === "asc" ? "desc" : "asc"));
        return prev;
      }
      setSortDir(key === "name" ? "asc" : "desc");
      return key;
    });
  }, []);

  const toggleGroup = useCallback((key: string) => {
    setCollapsed((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  }, []);

  // Fold rows into per-project groups. Terminal rows sharing a project key are
  // one group; the app + WebView rows collect into a single "System" group.
  const groups = useMemo<TaskGroup[]>(() => {
    const map = new Map<string, TaskGroup>();
    const order: string[] = [];
    for (const row of snap?.rows ?? []) {
      const isSystem = row.kind !== "terminal";
      const key = isSystem ? "__system__" : row.projectKey || "__unprojected__";
      const title = isSystem
        ? t("taskManager.systemGroup")
        : row.projectTitle || t("taskManager.ungrouped");
      let group = map.get(key);
      if (!group) {
        group = { key, title, rows: [], totalCpu: 0, totalMemory: 0, processCount: 0, isSystem };
        map.set(key, group);
        order.push(key);
      }
      group.rows.push(row);
      group.totalCpu += row.cpu;
      group.totalMemory += row.memory;
      group.processCount += row.processCount;
    }

    const cmpRow = (a: TaskUsageRow, b: TaskUsageRow): number => {
      let d: number;
      if (!sortKey) d = 0;
      else if (sortKey === "name") d = displayName(a).localeCompare(displayName(b));
      else d = (a[sortKey] as number) - (b[sortKey] as number);
      return sortDir === "asc" ? d : -d;
    };
    const aggregate = (g: TaskGroup): number | string => {
      if (sortKey === "name") return g.title;
      if (sortKey === "cpu") return g.totalCpu;
      if (sortKey === "memory") return g.totalMemory;
      return g.processCount;
    };

    const list = order.map((k) => map.get(k)!);
    for (const group of list) group.rows.sort(cmpRow);
    if (sortKey) {
      list.sort((a, b) => {
        const av = aggregate(a);
        const bv = aggregate(b);
        const d = typeof av === "string" ? av.localeCompare(bv as string) : (av as number) - (bv as number);
        return sortDir === "asc" ? d : -d;
      });
    }
    return list;
  }, [snap, sortKey, sortDir, displayName, t]);

  const handleKill = useCallback(
    async (row: TaskUsageRow) => {
      if (row.kind !== "terminal") return;
      setKilling(row.id);
      try {
        await api.terminalClose(row.id);
        const next = await api.taskManagerSnapshot();
        setSnap(next);
      } catch (e) {
        const msg = parseError(e);
        setLoadError(msg);
        onError?.(msg);
      } finally {
        setKilling(null);
      }
    },
    [onError]
  );

  const sortIndicator = (key: SortKey) =>
    sortKey === key ? (sortDir === "asc" ? " ▲" : " ▼") : "";

  const headerBtn = "inline-flex items-center whitespace-nowrap hover:text-gray-700 dark:hover:text-gray-200";

  const renderRow = (row: TaskUsageRow) => (
    <tr
      key={row.id}
      className="border-t border-gray-100 hover:bg-gray-50 dark:border-gray-800 dark:hover:bg-gray-800/40"
    >
      <td className="px-3 py-2">
        <div className="flex min-w-0 items-center gap-2 pl-4">
          <span className="shrink-0 text-gray-400" aria-hidden="true">
            {KIND_ICON[row.kind]}
          </span>
          <span className="truncate text-gray-900 dark:text-gray-100" title={displayName(row)}>
            {displayName(row)}
          </span>
        </div>
        {row.command && row.title && (
          <div className="truncate pl-10 text-xs text-gray-400" title={row.command}>
            {row.command}
          </div>
        )}
      </td>
      <td className="px-3 py-2 text-gray-500 dark:text-gray-400">{t(`taskManager.kind.${row.kind}`)}</td>
      <td className="px-3 py-2 text-right tabular-nums text-gray-500 dark:text-gray-400">{row.pid ?? "—"}</td>
      <td className="px-3 py-2 text-right tabular-nums">{formatCpu(row.cpu)}</td>
      <td className="px-3 py-2 text-right tabular-nums">{formatBytes(row.memory)}</td>
      <td className="px-3 py-2 text-right tabular-nums text-gray-500 dark:text-gray-400">{row.processCount}</td>
      <td className="px-3 py-2 text-right tabular-nums text-gray-500 dark:text-gray-400">
        {formatIdle(row.idleMs, t)}
      </td>
      <td className="px-3 py-2">
        <span
          className={`inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-xs ${
            row.status === "running"
              ? "bg-green-100 text-green-700 dark:bg-green-900/40 dark:text-green-300"
              : "bg-gray-100 text-gray-500 dark:bg-gray-800 dark:text-gray-400"
          }`}
        >
          {t(`taskManager.status.${row.status}`)}
        </span>
      </td>
      <td className="px-3 py-2 text-right">
        {row.kind === "terminal" ? (
          <button
            type="button"
            onClick={() => handleKill(row)}
            disabled={killing === row.id}
            className="rounded-md border border-red-200 px-2 py-1 text-xs font-medium text-red-600 transition-colors hover:bg-red-50 disabled:cursor-not-allowed disabled:opacity-50 dark:border-red-900/50 dark:text-red-400 dark:hover:bg-red-950/40"
          >
            {killing === row.id ? t("taskManager.ending") : t("taskManager.endTask")}
          </button>
        ) : (
          <span className="text-gray-300 dark:text-gray-600">—</span>
        )}
      </td>
    </tr>
  );

  return (
    <Modal open={open} onClose={onClose} title={t("taskManager.title")} subtitle={t("taskManager.subtitle")} width="2xl">
      <div className="p-4 sm:p-6">
        {loadError && (
          <div className="mb-3 rounded-lg border border-red-200 bg-red-50 px-3 py-2 text-sm text-red-700 dark:border-red-900/50 dark:bg-red-950/40 dark:text-red-300">
            {loadError}
          </div>
        )}

        {!snap ? (
          <div className="py-10 text-center text-sm text-gray-400">{t("taskManager.loading")}</div>
        ) : (
          <>
            <div className="overflow-x-auto rounded-xl border border-gray-200 dark:border-gray-700">
              <table className="w-full border-collapse text-sm">
                <thead className="bg-gray-50 text-xs uppercase tracking-wide text-gray-500 dark:bg-gray-800/60 dark:text-gray-400">
                  <tr>
                    <th className="px-3 py-2 text-left font-medium">
                      <button type="button" className={headerBtn} onClick={() => toggleSort("name")}>
                        {t("taskManager.columns.name")}
                        {sortIndicator("name")}
                      </button>
                    </th>
                    <th className="px-3 py-2 text-left font-medium">{t("taskManager.columns.kind")}</th>
                    <th className="px-3 py-2 text-right font-medium">{t("taskManager.columns.pid")}</th>
                    <th className="px-3 py-2 text-right font-medium">
                      <button type="button" className={headerBtn} onClick={() => toggleSort("cpu")}>
                        {t("taskManager.columns.cpu")}
                        {sortIndicator("cpu")}
                      </button>
                    </th>
                    <th className="px-3 py-2 text-right font-medium">
                      <button type="button" className={headerBtn} onClick={() => toggleSort("memory")}>
                        {t("taskManager.columns.memory")}
                        {sortIndicator("memory")}
                      </button>
                    </th>
                    <th className="px-3 py-2 text-right font-medium">
                      <button type="button" className={headerBtn} onClick={() => toggleSort("processCount")}>
                        {t("taskManager.columns.processes")}
                        {sortIndicator("processCount")}
                      </button>
                    </th>
                    <th className="px-3 py-2 text-right font-medium">{t("taskManager.columns.idle")}</th>
                    <th className="px-3 py-2 text-left font-medium">{t("taskManager.columns.status")}</th>
                    <th className="px-3 py-2 text-right font-medium">{t("taskManager.columns.action")}</th>
                  </tr>
                </thead>
                {groups.length === 0 ? (
                  <tbody>
                    <tr>
                      <td colSpan={9} className="px-3 py-10 text-center text-sm text-gray-400">
                        {t("taskManager.empty")}
                      </td>
                    </tr>
                  </tbody>
                ) : (
                  groups.map((group) => {
                    const isCollapsed = collapsed.has(group.key);
                    return (
                      <tbody key={group.key}>
                        <tr className="border-t border-gray-200 bg-gray-50/70 dark:border-gray-700 dark:bg-gray-800/30">
                          <td colSpan={9} className="px-2 py-1.5">
                            <button
                              type="button"
                              onClick={() => toggleGroup(group.key)}
                              aria-expanded={!isCollapsed}
                              className="flex w-full items-center gap-2 rounded-md px-1 py-0.5 text-left hover:bg-gray-100 dark:hover:bg-gray-800/60"
                            >
                              <span className="w-3 shrink-0 text-gray-400" aria-hidden="true">
                                {isCollapsed ? "▸" : "▾"}
                              </span>
                              <span className="truncate text-sm font-semibold text-gray-700 dark:text-gray-200">
                                {group.title}
                              </span>
                              <span className="shrink-0 text-xs text-gray-400">
                                {t("taskManager.taskCount", { count: group.rows.length })}
                              </span>
                              <span className="ml-auto shrink-0 tabular-nums text-xs text-gray-500 dark:text-gray-400">
                                {formatCpu(group.totalCpu)} · {formatBytes(group.totalMemory)} ·{" "}
                                {t("taskManager.processesSuffix", { count: group.processCount })}
                              </span>
                            </button>
                          </td>
                        </tr>
                        {!isCollapsed && group.rows.map(renderRow)}
                      </tbody>
                    );
                  })
                )}
                <tfoot className="bg-gray-50 font-medium dark:bg-gray-800/60">
                  <tr className="border-t border-gray-200 dark:border-gray-700">
                    <td colSpan={3} className="px-3 py-2 text-right text-gray-500 dark:text-gray-400">
                      {t("taskManager.total")}
                    </td>
                    <td className="px-3 py-2 text-right tabular-nums">{formatCpu(snap.totalCpu)}</td>
                    <td className="px-3 py-2 text-right tabular-nums">{formatBytes(snap.totalMemory)}</td>
                    <td className="px-3 py-2 text-right tabular-nums">{snap.processCount}</td>
                    <td colSpan={3} />
                  </tr>
                </tfoot>
              </table>
            </div>

            <div className="mt-2 flex flex-wrap items-center justify-between gap-2 text-xs text-gray-400 dark:text-gray-500">
              <span>
                {snap.supported
                  ? t("taskManager.sampledAt", { time: new Date(snap.sampledAtMs).toLocaleTimeString() })
                  : t("taskManager.unsupported")}
              </span>
              <span>{t("taskManager.hint")}</span>
            </div>
          </>
        )}
      </div>
    </Modal>
  );
});
