import React from "react";
import { useTranslation } from "react-i18next";
import type { AiSessionRequest, AiSessionRow } from "../types/domain";
import { AiRequestDialog } from "./AiRequestDialog";

/** Values with a name of their own in the UI's language; the rest is shown as it is. */
const NAMED = new Set(["auth", "read_only", "https", "path_style", "proxy"]);

/**
 * An agent asks to save, edit or delete a session (MCP create_session ...): everything that
 * will be written, or what changes. Not shown when the settings allow MCP actions without asking.
 */
export const AiSessionDialog: React.FC<{
  request: AiSessionRequest;
  more: number;
  onAnswer: (accept: boolean) => void;
}> = ({ request, more, onAnswer }) => {
  const { t } = useTranslation();
  const { action, client, name, target, rows, warnings } = request;
  const value = (row: AiSessionRow, text: string | null) =>
    text === null ? <i>{t("ai.session.empty")}</i> : NAMED.has(row.field) ? t(`ai.session.value.${text}`, text) : text;
  return (
    <AiRequestDialog
      requestKey={request.requestId}
      title={t(`ai.session.title.${action}`, { client })}
      message={t(`ai.session.message.${action}`, { client, name, target })}
      reason={request.reason}
      note={t(`ai.session.note.${action}`)}
      allowLabel={t(`ai.session.allow.${action}`)}
      danger={action === "delete"}
      more={more}
      onAnswer={onAnswer}
    >
      <div className="confirm-detail ai-session-rows">
        <table>
          <tbody>
            {rows.map((row) => (
              <tr key={row.field}>
                <th scope="row">{t(`ai.session.field.${row.field}`, row.field)}</th>
                <td>
                  {action === "update" ? (
                    <>
                      <del>{value(row, row.before)}</del>
                      <span aria-hidden="true"> → </span>
                      <ins>{value(row, row.after)}</ins>
                    </>
                  ) : (
                    value(row, row.after ?? row.before)
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {warnings.map((w) => (
        <p key={w.kind} className="ai-session-warning">
          {t(`ai.session.warning.${w.kind}`, { names: (w.sessions ?? []).join(t("ai.session.comma")) })}
        </p>
      ))}
    </AiRequestDialog>
  );
};
