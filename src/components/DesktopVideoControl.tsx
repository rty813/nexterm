import { useState } from "react";
import { LoaderCircle, SlidersHorizontal } from "lucide-react";
import { useTranslation } from "react-i18next";
import { backend } from "../services/backend";
import type { DesktopConfig } from "../types/domain";
import { desktopPreset, desktopQualityPresets, type DesktopKind, type DesktopPreset } from "../utils/nodeDesktop";

/** Keep the live preset and any outstanding command across menu close and suspension. */
export function useDesktopQuality(pane: string, initial: DesktopConfig["quality"]) {
  const [active, setActive] = useState(() => desktopPreset(initial).quality);
  const [pending, setPending] = useState<DesktopPreset | null>(null);
  const apply = async (quality: DesktopPreset) => {
    if (pending || active === quality) return;
    setPending(quality);
    try {
      await backend.desktopQuality(pane, desktopPreset(quality));
      setActive(quality);
    } finally {
      setPending(null);
    }
  };
  return { active, pending, apply };
}

interface Props {
  kind: DesktopKind;
  quality: ReturnType<typeof useDesktopQuality>;
  canReconnect: boolean;
  onRdpReconnect: (quality: DesktopPreset) => void;
}

export function DesktopVideoControl({ kind, quality, canReconnect, onRdpReconnect }: Props) {
  const { t } = useTranslation();
  // RDP renegotiates on reconnect. Close the menu to discard an unapplied choice.
  const [draft, setDraft] = useState(quality.active);
  const [failed, setFailed] = useState(false);
  const rdp = kind === "rdp";
  const selected = rdp ? draft : quality.active;
  const choose = (preset: DesktopPreset) => {
    if (rdp) return setDraft(preset);
    setFailed(false);
    void quality.apply(preset).catch(() => setFailed(true));
  };
  return (
    <section>
      <h4><SlidersHorizontal size={14} />{t("nodes.desktop.quality")}</h4>
      <div className="desktop-quality-options" role="group" aria-label={t("nodes.desktop.quality")}
        aria-busy={!!quality.pending}>
        {desktopQualityPresets.map((preset) => (
          <button type="button" key={preset} aria-pressed={selected === preset}
            disabled={!!quality.pending || (rdp && !canReconnect)} onClick={() => choose(preset)}>
            {quality.pending === preset && <LoaderCircle className="desktop-quality-spinner" size={12} />}
            {t("nodes.desktop.mode." + preset)}
          </button>
        ))}
      </div>
      {rdp && !canReconnect && <p className="desktop-quality-hint">{t("nodes.desktop.reconnectBlocked")}</p>}
      {rdp && canReconnect && draft !== quality.active && (
        <button className="desktop-quality-apply" type="button" onClick={() => onRdpReconnect(draft)}>
          {t("nodes.desktop.applyRdp")}
        </button>
      )}
      {failed && <p className="desktop-quality-error" role="alert">{t("nodes.desktop.qualityFailed")}</p>}
    </section>
  );
}
