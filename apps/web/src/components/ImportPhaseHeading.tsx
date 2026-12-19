import { useEffect, useRef, type MutableRefObject, type ReactNode } from "react";

/** The heading of a phase of the import. It takes focus when it appears because the user asked for it. */
export function ImportPhaseHeading({ children, userCaused }: { children: ReactNode; userCaused: MutableRefObject<boolean> }) {
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => {
    if (userCaused.current) heading.current?.focus();
  }, [userCaused]);
  return (
    <h4 ref={heading} tabIndex={-1} className="text-sm font-semibold text-foreground focus:outline-none focus-visible:underline">
      {children}
    </h4>
  );
}
