/** The channels up to the last one reported: a source pads its list with zeros
 *  for channels that do not exist. A zero between live channels stays, drawn
 *  as absent, so every channel keeps its number. */
export function reportedChannels(values: readonly number[] | null | undefined): readonly number[] {
  if (!values) return [];
  let end = values.length;
  while (end > 0 && values[end - 1] <= 0) end -= 1;
  return values.slice(0, end);
}
