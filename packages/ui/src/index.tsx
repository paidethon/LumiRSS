import React from "react";
import { Dialog } from "@base-ui/react/dialog";

export interface ButtonProps extends React.ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: "primary" | "secondary" | "ghost" | "danger";
  size?: "sm" | "md";
}

export const Button = React.forwardRef<HTMLButtonElement, ButtonProps>(function Button(
  { variant = "secondary", size = "md", className = "", style, children, ...rest },
  ref,
) {
  const baseStyle: React.CSSProperties = {
    minHeight: size === "sm" ? 36 : 44,
    padding: size === "sm" ? "6px 12px" : "8px 16px",
    borderRadius: "var(--lumi-radius-md)",
    fontSize: size === "sm" ? "13px" : "14px",
    fontWeight: 500,
    cursor: rest.disabled ? "not-allowed" : "pointer",
    opacity: rest.disabled ? 0.55 : 1,
    touchAction: "manipulation",
    display: "inline-flex",
    alignItems: "center",
    justifyContent: "center",
    gap: "6px",
    border: "1px solid var(--lumi-border)",
    background:
      variant === "primary"
        ? "var(--lumi-accent)"
        : variant === "danger"
          ? "var(--lumi-danger)"
          : variant === "ghost"
            ? "transparent"
            : "var(--lumi-bg-surface)",
    color:
      variant === "primary" || variant === "danger"
        ? "var(--lumi-accent-fg)"
        : "var(--lumi-fg-primary)",
    ...style,
  };

  return (
    <button
      ref={ref}
      type="button"
      className={`lumi-focusable lumi-btn ${className}`.trim()}
      style={baseStyle}
      {...rest}
    >
      {children}
    </button>
  );
});

export interface IconButtonProps
  extends Omit<React.ButtonHTMLAttributes<HTMLButtonElement>, "aria-label"> {
  label: string;
  active?: boolean;
}

export const IconButton = React.forwardRef<HTMLButtonElement, IconButtonProps>(function IconButton(
  { label, active = false, className = "", style, children, ...rest },
  ref,
) {
  return (
    <button
      ref={ref}
      type="button"
      aria-label={label}
      title={label}
      aria-pressed={active}
      className={`lumi-focusable lumi-touch-target ${className}`.trim()}
      style={{
        minWidth: 44,
        minHeight: 44,
        padding: "8px",
        touchAction: "manipulation",
        borderRadius: "var(--lumi-radius-md)",
        border: active ? "1px solid var(--lumi-accent)" : "1px solid transparent",
        background: active ? "var(--lumi-accent-soft)" : "transparent",
        color: active ? "var(--lumi-accent)" : "var(--lumi-fg-secondary)",
        display: "inline-flex",
        alignItems: "center",
        justifyContent: "center",
        cursor: rest.disabled ? "not-allowed" : "pointer",
        ...style,
      }}
      {...rest}
    >
      {children}
    </button>
  );
});

export interface TextFieldProps extends React.InputHTMLAttributes<HTMLInputElement> {
  label: string;
  error?: string;
}

export const TextField = React.forwardRef<HTMLInputElement, TextFieldProps>(function TextField(
  { label, error, id, style, ...rest },
  ref,
) {
  const autoId = React.useId();
  const inputId = id ?? autoId;
  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
      <label
        htmlFor={inputId}
        style={{ fontSize: 13, fontWeight: 600, color: "var(--lumi-fg-secondary)" }}
      >
        {label}
      </label>
      <input
        ref={ref}
        id={inputId}
        className="lumi-focusable"
        style={{
          minHeight: 44,
          padding: "8px 12px",
          borderRadius: "var(--lumi-radius-md)",
          border: `1px solid ${error ? "var(--lumi-danger)" : "var(--lumi-border)"}`,
          background: "var(--lumi-bg-surface)",
          color: "var(--lumi-fg-primary)",
          fontSize: 14,
          ...style,
        }}
        {...rest}
      />
      {error ? (
        <span role="alert" style={{ fontSize: 12, color: "var(--lumi-danger)" }}>
          {error}
        </span>
      ) : null}
    </div>
  );
});

export interface ModalDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  description?: string;
  maxWidth?: number;
  children: React.ReactNode;
}

export function ModalDialog({
  open,
  onOpenChange,
  title,
  description,
  maxWidth = 540,
  children,
}: ModalDialogProps): React.ReactElement {
  return (
    <Dialog.Root open={open} onOpenChange={onOpenChange}>
      <Dialog.Portal>
        <Dialog.Backdrop
          style={{
            position: "fixed",
            inset: 0,
            background: "rgba(0, 0, 0, 0.45)",
            zIndex: 50,
          }}
        />
        <Dialog.Popup
          style={{
            position: "fixed",
            top: "50%",
            left: "50%",
            transform: "translate(-50%, -50%)",
            width: `min(${maxWidth}px, calc(100vw - 24px - var(--lumi-safe-left, 0px) - var(--lumi-safe-right, 0px)))`,
            maxHeight: "calc(100dvh - 32px - var(--lumi-safe-top, 0px) - var(--lumi-safe-bottom, 0px))",
            overflowY: "auto",
            background: "var(--lumi-bg-elevated)",
            color: "var(--lumi-fg-primary)",
            border: "1px solid var(--lumi-border)",
            borderRadius: "var(--lumi-radius-lg)",
            padding: "20px",
            paddingBottom: "calc(20px + var(--lumi-safe-bottom, 0px))",
            zIndex: 51,
          }}
        >
          <div
            style={{
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 12,
              marginBottom: 12,
            }}
          >
            <Dialog.Title style={{ fontSize: 17, fontWeight: 700, margin: 0 }}>
              {title}
            </Dialog.Title>
            <Dialog.Close
              aria-label="关闭窗口"
              className="lumi-focusable"
              style={{
                minWidth: 44,
                minHeight: 44,
                borderRadius: "var(--lumi-radius-md)",
                border: "1px solid var(--lumi-border)",
                background: "transparent",
                color: "var(--lumi-fg-secondary)",
                cursor: "pointer",
              }}
            >
              ✕
            </Dialog.Close>
          </div>
          {description ? (
            <Dialog.Description
              style={{ fontSize: 13, color: "var(--lumi-fg-secondary)", marginBottom: 16 }}
            >
              {description}
            </Dialog.Description>
          ) : null}
          {children}
        </Dialog.Popup>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

export interface BadgeProps {
  tone?: "neutral" | "accent" | "success" | "warning" | "danger";
  children: React.ReactNode;
  title?: string;
}

const BADGE_TONE_STYLES: Record<
  NonNullable<BadgeProps["tone"]>,
  { background: string; color: string; border: string }
> = {
  neutral: {
    background: "var(--lumi-bg-subtle)",
    color: "var(--lumi-fg-secondary)",
    border: "1px solid var(--lumi-border)",
  },
  accent: {
    background: "var(--lumi-accent-soft)",
    color: "var(--lumi-accent)",
    border: "1px solid transparent",
  },
  success: {
    background: "color-mix(in srgb, var(--lumi-success) 14%, var(--lumi-bg-subtle))",
    color: "var(--lumi-success)",
    border: "1px solid color-mix(in srgb, var(--lumi-success) 35%, var(--lumi-border))",
  },
  warning: {
    background: "var(--lumi-accent-soft)",
    color: "var(--lumi-accent)",
    border: "1px solid var(--lumi-border)",
  },
  danger: {
    background: "color-mix(in srgb, var(--lumi-danger) 12%, var(--lumi-bg-subtle))",
    color: "var(--lumi-danger)",
    border: "1px solid color-mix(in srgb, var(--lumi-danger) 30%, var(--lumi-border))",
  },
};

export function Badge({
  tone = "neutral",
  children,
  title,
}: BadgeProps): React.ReactElement {
  const palette = BADGE_TONE_STYLES[tone];
  return (
    <span
      title={title}
      style={{
        display: "inline-flex",
        alignItems: "center",
        verticalAlign: "middle",
        fontSize: 11,
        fontWeight: 600,
        lineHeight: 1.2,
        padding: "2px 8px",
        borderRadius: "999px",
        background: palette.background,
        color: palette.color,
        border: palette.border,
      }}
    >
      {children}
    </span>
  );
}

export interface StatusBannerProps {
  tone?: "info" | "success" | "warning" | "danger";
  message: React.ReactNode;
  onDismiss?: () => void;
}

const STATUS_BANNER_TONE_STYLES: Record<
  NonNullable<StatusBannerProps["tone"]>,
  { background: string; color: string; border: string }
> = {
  info: {
    background: "var(--lumi-bg-subtle)",
    color: "var(--lumi-fg-primary)",
    border: "1px solid var(--lumi-border)",
  },
  success: {
    background: "color-mix(in srgb, var(--lumi-success) 10%, var(--lumi-bg-surface))",
    color: "var(--lumi-success)",
    border: "1px solid color-mix(in srgb, var(--lumi-success) 35%, var(--lumi-border))",
  },
  warning: {
    background: "var(--lumi-accent-soft)",
    color: "var(--lumi-fg-primary)",
    border: "1px solid var(--lumi-border)",
  },
  danger: {
    background: "color-mix(in srgb, var(--lumi-danger) 10%, var(--lumi-bg-surface))",
    color: "var(--lumi-danger)",
    border: "1px solid color-mix(in srgb, var(--lumi-danger) 35%, var(--lumi-border))",
  },
};

export function StatusBanner({
  tone = "info",
  message,
  onDismiss,
}: StatusBannerProps): React.ReactElement {
  const palette = STATUS_BANNER_TONE_STYLES[tone];
  const role = tone === "danger" ? "alert" : "status";

  return (
    <div
      role={role}
      style={{
        display: "flex",
        alignItems: "flex-start",
        justifyContent: "space-between",
        gap: 12,
        padding: "10px 12px",
        borderRadius: "var(--lumi-radius-md)",
        background: palette.background,
        color: palette.color,
        border: palette.border,
        fontSize: 13,
        lineHeight: 1.45,
      }}
    >
      <div style={{ flex: 1, minWidth: 0 }}>{message}</div>
      {onDismiss ? (
        <button
          type="button"
          aria-label="关闭提示"
          className="lumi-focusable"
          onClick={onDismiss}
          style={{
            flexShrink: 0,
            minWidth: 36,
            minHeight: 36,
            padding: 0,
            touchAction: "manipulation",
            borderRadius: "var(--lumi-radius-sm)",
            border: "1px solid var(--lumi-border)",
            background: "transparent",
            color: "inherit",
            cursor: "pointer",
            fontSize: 14,
            lineHeight: 1,
          }}
        >
          ✕
        </button>
      ) : null}
    </div>
  );
}

export * from "./multi-modal";
export * from "./bookshelf-bilingual";
export * from "./reading-agent";
