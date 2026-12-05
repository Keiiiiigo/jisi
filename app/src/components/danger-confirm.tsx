export function DangerConfirm({
  label,
  title,
  detail,
  confirmLabel,
  busy = false,
  onConfirm,
  onCancel,
}: {
  label: string;
  title: string;
  detail: string;
  confirmLabel: string;
  busy?: boolean;
  onConfirm: () => void;
  onCancel: () => void;
}) {
  return (
    <div className="trash-confirm" role="group" aria-label={label}>
      <strong>{title}</strong>
      <span>{detail}</span>
      <div>
        <button className="danger-action" type="button" onClick={onConfirm} disabled={busy}>
          {confirmLabel}
        </button>
        <button type="button" onClick={onCancel} disabled={busy}>
          取消
        </button>
      </div>
    </div>
  );
}
