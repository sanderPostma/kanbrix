import { type InputHTMLAttributes, forwardRef, useId, useState } from "react";
import { Eye, EyeOff } from "lucide-react";
import { cn } from "../../lib/utils";

export interface InputProps extends InputHTMLAttributes<HTMLInputElement> {
  label?: string;
  error?: string;
  helperText?: string;
  /** What a password field holds, as its show and hide button calls it. */
  noun?: string;
}

export const Input = forwardRef<HTMLInputElement, InputProps>(
  ({ className, label, error, helperText, noun = "password", id, type, ...props }, ref) => {
        const generatedId = useId();
    const inputId = id || generatedId;
    const isPassword = type === "password";
    const [passwordVisible, setPasswordVisible] = useState(false);
    const field = (
      <input
        id={inputId}
        type={isPassword && passwordVisible ? "text" : type}
        aria-invalid={error ? true : undefined}
        aria-describedby={error || helperText ? `${inputId}-hint` : undefined}
        ref={ref}
        className={cn(
          "flex w-full rounded-[var(--input-radius)] border bg-card text-sm font-normal text-foreground shadow-[0_1px_2px_rgb(0_0_0/0.04)]",
          isPassword ? "password-input ps-3 pe-10" : "px-3",
          "placeholder:text-muted-foreground/75",
          "transition-[border-color,box-shadow,background-color] duration-150",
          "disabled:cursor-not-allowed disabled:opacity-55 disabled:bg-secondary/70",
          error
            ? "border-destructive focus-visible:border-destructive"
            : "border-input hover:border-foreground/35",
          className
        )}
        {...props}
      />
    );

    return (
      <div className="w-full space-y-1.5">
        {label && (
          <label htmlFor={inputId} className="block text-xs font-semibold text-foreground tracking-wide mb-0.5">
            {label}
          </label>
        )}
        {isPassword ? (
          <div className="relative">
            {field}
            <button
              type="button"
              aria-label={passwordVisible ? `Hide ${noun}` : `Show ${noun}`}
              aria-controls={inputId}
              disabled={props.disabled}
              onClick={() => setPasswordVisible(visible => !visible)}
              className="absolute inset-y-px end-px grid w-10 place-items-center rounded-e-[var(--input-radius)] text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-offset-[-2px] disabled:cursor-not-allowed disabled:opacity-50"
            >
              {passwordVisible ? <EyeOff size={17} aria-hidden="true" /> : <Eye size={17} aria-hidden="true" />}
            </button>
          </div>
        ) : field}
        {error ? (
          <p id={`${inputId}-hint`} className="motion-feedback text-xs text-destructive font-medium">{error}</p>
        ) : helperText ? (
          <p id={`${inputId}-hint`} className="text-xs text-muted-foreground">{helperText}</p>
        ) : null}
      </div>
    );
  }
);

Input.displayName = "Input";
