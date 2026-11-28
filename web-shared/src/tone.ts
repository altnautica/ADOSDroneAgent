// The semantic status tone a surface colours a state with. Text never relies
// on the colour alone: each caller pairs the tone with a word or an icon.

/** A semantic status colour keyed off a link/service state string. */
export type Tone = "ok" | "warn" | "err" | "muted";
