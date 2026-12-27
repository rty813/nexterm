import React from "react";
import { useTranslation } from "react-i18next";
import { CircleCheck, CircleX, Clock, Loader2, X } from "lucide-react";
import { installPercent, isIdle, runningItem, type InstallQueue } from "../utils/adbInstall";
import { formatBytes } from "../utils/serverStats";

const ICONS = { done: CircleCheck, failed: CircleX } as const;

/** APK installs of the shown device: the running one with its progress, results, what waits. */
export const AdbInstallCard: React.FC<{ queue: InstallQueue; onDismiss: (id: string) => void }> = ({ queue, onDismiss }) => {
  const { t } = useTranslation();
  if (!queue.items.length) return null;
  const active = runningItem(queue);
  const percent = active ? installPercent(active) : null;
  const rest = queue.items.filter((x) => x !== active);
  const failed = queue.items.some((x) => x.stage === "failed");
  return (
    <section className={`adb-install-card ${failed ? "has-failed" : isIdle(queue) ? "all-done" : ""}`} aria-label={t("adbPanel.installs.title")}>
      <div className="adb-install-head">
        {active && <Loader2 size={14} className="spin" />}
        <span className="adb-install-name" title={queue.device}>
          {t(active ? "adbPanel.installs.title" : "adbPanel.installs.finished")} · {queue.device}
        </span>
        {active && queue.count > 1 && (
          <span className="adb-install-position" title={t("adbPanel.installs.position", { index: active.index, count: queue.count })}>
            {active.index}/{queue.count}
          </span>
        )}
      </div>
      {active && (
        <>
          <div className="adb-install-name" title={active.name}>{active.name}</div>
          <div
            className={`update-progress-track ${percent === null ? "indeterminate" : ""}`}
            role="progressbar"
            aria-label={active.name}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={percent ?? undefined}
          >
            <div className="update-progress-fill" style={percent === null ? undefined : { width: `${percent}%` }} />
          </div>
          <div className="adb-install-sub">
            <span role="status">{t(`adbPanel.installs.${active.stage}`)}</span>
            {percent !== null && <span>{percent}% · {formatBytes(active.sent)} / {formatBytes(active.total)}</span>}
            {active.stage === "installing" && <span>{t("adbPanel.installs.installingHint")}</span>}
          </div>
        </>
      )}
      {rest.length > 0 && (
        <div className="adb-install-list">
          {rest.map((x) => {
            const Icon = x.stage === "done" || x.stage === "failed" ? ICONS[x.stage] : Clock;
            return (
              <div key={x.id} className={`adb-install-item ${x.stage}`}>
                <Icon size={14} />
                <div role={x.stage === "failed" ? "alert" : undefined}>
                  <div className="adb-install-name" title={x.name}>{x.name}</div>
                  <div className="adb-install-sub">{t(`adbPanel.installs.${x.stage}`)}</div>
                  {x.error && <div className="adb-install-error">{x.error}</div>}
                </div>
                {x.stage === "failed" && (
                  <button type="button" className="icon-btn-xs" title={t("adbPanel.installs.dismiss")} aria-label={t("adbPanel.installs.dismiss")} onClick={() => onDismiss(x.id)}>
                    <X size={13} />
                  </button>
                )}
              </div>
            );
          })}
        </div>
      )}
    </section>
  );
};
