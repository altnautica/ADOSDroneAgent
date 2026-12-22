import type { ReactNode } from "react";

/** Cards one or two to a row, by the width there is (`styles/ui.css`). A child
 *  with the `card-grid-full` class always takes a whole row. */
export function CardGrid({ children }: { children: ReactNode }) {
  return (
    <div className="card-grid-host">
      <div className="card-grid">{children}</div>
    </div>
  );
}
