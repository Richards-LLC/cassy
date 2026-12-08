/**
 * A 2D context that draws nothing and writes down everything asked of it, so a
 * test can compare two frames by what they were told to draw, without a canvas.
 */
export type Drawn = { ctx: CanvasRenderingContext2D; calls: string[] };

export function recordingCanvas(): Drawn {
  const calls: string[] = [];
  const gradient = { addColorStop: (...args: unknown[]) => calls.push(`stop ${JSON.stringify(args)}`) };
  const ctx = new Proxy({}, {
    get: (_, name: string) => (...args: unknown[]) => {
      calls.push(`${name} ${JSON.stringify(args)}`);
      return name === "createRadialGradient" ? gradient : undefined;
    },
    set: (_, name: string, value: unknown) => { calls.push(`${name}= ${JSON.stringify(value)}`); return true; },
  }) as unknown as CanvasRenderingContext2D;
  return { ctx, calls };
}

/** What a show's frame at `ms` was told to draw. */
export const framesOf = (draw: (ctx: CanvasRenderingContext2D) => void): string => {
  const { ctx, calls } = recordingCanvas();
  draw(ctx);
  return calls.join("\n");
};

/** How many marks (strokes and fills) the calls put on the canvas. */
export const marksIn = (calls: string): number => calls.split("\n").filter(call => /^(stroke|fill|fillRect) /.test(call)).length;
