import type { ReactNode } from "react";

import { Card, CardContent, CardHeader, CardTitle } from "@ados/web-shared/ui/card.tsx";

/** One titled group of readings on the System screen. */
export function SystemCard({ title, trailing, children }: { title: string; trailing?: ReactNode; children: ReactNode }) {
  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex min-h-[1.25rem] items-center justify-between gap-[0.5rem]">
          <h2>{title}</h2>
          {trailing}
        </CardTitle>
      </CardHeader>
      <CardContent>{children}</CardContent>
    </Card>
  );
}
