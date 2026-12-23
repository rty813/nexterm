/** Map the scroll viewport to process rows. The single expanded command
 * inserts a variable-height detail row immediately below its parent. */
export function processWindow(
  count: number, top: number, height: number, rowHeight: number, expanded: number, detailHeight: number
) {
  const buffer = 6;
  const extra = expanded >= 0 && expanded < count ? detailHeight : 0;
  const boundary = (expanded + 1) * rowHeight;
  const indexAt = (offset: number) => {
    if (extra && offset >= boundary && offset < boundary + extra) return expanded;
    const y = offset >= boundary ? offset - extra : offset;
    return Math.max(0, Math.min(count - 1, Math.floor(y / rowHeight)));
  };
  const start = Math.max(0, indexAt(top) - buffer);
  const end = Math.min(count, indexAt(top + height) + buffer + 1);
  return {
    start, end,
    above: start * rowHeight + (expanded < start ? extra : 0),
    below: (count - end) * rowHeight + (expanded >= end ? extra : 0),
  };
}
