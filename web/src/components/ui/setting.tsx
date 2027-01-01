import type { ReactNode } from "react";
import { cn } from "@/lib/cn";

/** One page of 「设置」: its title and what it is for, then its sections, in a centered column. */
export function SettingsPage({
  title,
  desc,
  action,
  children,
}: {
  title: string;
  desc?: ReactNode;
  /** Buttons at the title's right end. */
  action?: ReactNode;
  children: ReactNode;
}) {
  return (
    <div className="mx-auto flex w-full max-w-[760px] flex-col gap-7 px-4 pt-5 pb-12 md:px-8 md:pt-[52px]">
      <header className="flex flex-wrap items-end gap-3">
        <div className="min-w-0 flex-1 md:min-w-60">
          <h1 className="m-0 text-[20px] leading-tight font-semibold">{title}</h1>
          {desc && <p className="m-0 mt-1.5 text-[13px] text-secondary">{desc}</p>}
        </div>
        {action}
      </header>
      {children}
    </div>
  );
}

export function Section({ title, children }: { title?: string; children: ReactNode }) {
  return (
    <section className="flex flex-col gap-2">
      {title && <h2 className="m-0 text-[13px] font-semibold">{title}</h2>}
      <div className="divide-y divide-border rounded-xl border border-border">{children}</div>
    </section>
  );
}

/** A setting: its name and what it does at the left, its control at the right; `below`, what needs the whole width. */
export function Row({
  label,
  hint,
  children,
  below,
  testId,
}: {
  label: string;
  hint?: ReactNode;
  children?: ReactNode;
  below?: ReactNode;
  testId?: string;
}) {
  return (
    <div data-testid={testId} className="flex flex-col gap-2.5 px-4 py-3 text-[13px]">
      <div className="flex flex-wrap items-center gap-x-6 gap-y-2">
        <div className="min-w-[min(100%,160px)] flex-1 md:min-w-[200px]">
          <div>{label}</div>
          {hint && <div className="mt-0.5 text-[12px] text-secondary">{hint}</div>}
        </div>
        {children != null && <div className="max-w-full shrink-0">{children}</div>}
      </div>
      {below}
    </div>
  );
}

/** What went wrong with a setting, under it. */
export function RowError({ testId, children }: { testId?: string; children: ReactNode }) {
  return (
    <div data-testid={testId} className="text-[12px] text-error select-text">
      {children}
    </div>
  );
}

export function Switch({
  label,
  on,
  onChange,
  testId,
}: {
  label: string;
  /** `null`: not read yet. */
  on: boolean | null;
  onChange: (on: boolean) => void;
  testId: string;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-label={label}
      aria-checked={on ?? false}
      disabled={on == null}
      data-testid={testId}
      onClick={() => onChange(!on)}
      className={cn(
        "flex h-[20px] w-[34px] shrink-0 items-center rounded-full p-[2px] transition-colors focus-ring disabled:opacity-50",
        on ? "bg-accent" : "bg-text/20",
      )}
    >
      <span
        aria-hidden
        className={cn("size-[16px] rounded-full bg-white shadow-sm transition-transform", on && "translate-x-[14px]")}
      />
    </button>
  );
}

/** A few choices side by side, the chosen one raised. */
export function Segmented<T extends string>({
  label,
  value,
  options,
  onChange,
  disabled,
  testId,
}: {
  label: string;
  value: T | "";
  options: { value: T; label: string }[];
  onChange: (v: T) => void;
  disabled?: boolean;
  testId: string;
}) {
  return (
    <div role="radiogroup" aria-label={label} className="flex w-fit max-w-full flex-wrap rounded-lg bg-text/6 p-[2px]">
      {options.map((o) => (
        <button
          key={o.value}
          type="button"
          role="radio"
          aria-checked={value === o.value}
          disabled={disabled}
          data-testid={`${testId}-${o.value}`}
          onClick={() => onChange(o.value)}
          className={cn(
            "h-[24px] rounded-md px-2.5 text-[12px] focus-ring",
            value === o.value
              ? "bg-ground font-medium shadow-[0_0_0_var(--hairline)_var(--color-hairline),0_1px_2px_rgb(0_0_0/0.08)] dark:bg-text/15"
              : "text-secondary hover:text-text",
          )}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}
