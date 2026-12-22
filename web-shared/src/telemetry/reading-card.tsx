import type { ReactNode } from "react";

import { Card, CardContent, CardHeader, CardTitle } from "../ui/card";
import { PwmBars } from "../ui/instruments/pwm-bars";
import { reportedChannels, type PulseWidths } from "./channels";

export function ReadingCard({ title, children }: { title: string; children: ReactNode }) {
  return (
    <Card>
      <CardHeader>
        <CardTitle>{title}</CardTitle>
      </CardHeader>
      <CardContent>{children}</CardContent>
    </Card>
  );
}

/** An instrument drawing beside its rows. */
export function InstrumentCard({ title, instrument, children }: { title: string; instrument: ReactNode; children: ReactNode }) {
  return (
    <ReadingCard title={title}>
      <div className="flex flex-wrap items-center gap-4">
        <div className="mx-auto shrink-0">{instrument}</div>
        <div className="min-w-40 flex-1">{children}</div>
      </div>
    </ReadingCard>
  );
}

/** A full-width row of pulse-width bars, or why there are none. */
export function ChannelCard({
  title,
  values,
  channelLabel,
  empty,
}: {
  title: string;
  values: PulseWidths | null | undefined;
  channelLabel: (n: number) => string;
  empty: string;
}) {
  const channels = reportedChannels(values);
  return (
    <div className="card-grid-full">
      <ReadingCard title={title}>
        {channels.length > 0 ? (
          <PwmBars values={channels} channelLabel={channelLabel} />
        ) : (
          <p className="text-sm text-muted-foreground">{empty}</p>
        )}
      </ReadingCard>
    </div>
  );
}
