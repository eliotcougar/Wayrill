import { useLanguage } from '../language';
import useModalDialog from './useModalDialog';
import { X } from 'lucide-react';
import { useId, useRef, type ReactNode } from 'react';

export default function Dialog({
  title,
  children,
  onClose,
  footer,
  busy = false,
  className = '',
}: {
  title: string;
  children: ReactNode;
  onClose: () => void;
  footer?: ReactNode;
  busy?: boolean;
  className?: string;
}) {
  const { t } = useLanguage();
  const ref = useRef<HTMLDialogElement>(null);
  useModalDialog(ref);
  const titleId = useId();
  return (
    <dialog
      ref={ref}
      className={`app-dialog ${className}`}
      onClose={onClose}
      onCancel={(event) => {
        if (busy) event.preventDefault();
      }}
      aria-labelledby={titleId}
    >
      <div className="dialog-header">
        <h2 id={titleId}>{title}</h2>
        <button
          className="icon-button"
          aria-label={t('Close dialog')}
          disabled={busy}
          onClick={onClose}
        >
          <X size={18} />
        </button>
      </div>
      <div className="dialog-body">{children}</div>
      <div className="dialog-footer">
        {footer ?? (
          <button className="primary-button" disabled={busy} onClick={onClose}>
            {t('Done')}
          </button>
        )}
      </div>
    </dialog>
  );
}
