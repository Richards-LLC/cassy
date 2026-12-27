/**
 * The browser fires pointerup when the finger lifts,
 * and only then dispatches the tap's mousedown (which moves focus off the
 * field) and its click, in later tasks.
 */
export interface DeferredRenderOptions {
  readonly render: () => void;
  readonly afterGesture: (run: () => void) => void;
  readonly touchWindow?: (run: () => void) => void;
}

export class DeferredRenderScheduler {
  private renderPending = false;
  private gestureDepth = 0;
  private awaitingTap = false;
  private touchGeneration = 0;

  constructor(private readonly options: DeferredRenderOptions) {}

  defer(): void {
    this.renderPending = true;
  }

  deferDuringGesture(): boolean {
    if (this.gestureDepth === 0) return false;
    this.defer();
    return true;
  }

  settled(): void {
    this.renderPending = false;
  }

  get pending(): boolean {
    return this.renderPending;
  }

  gestureStarted(): void {
    this.gestureDepth += 1;
  }

  gestureEnded(): void {
    this.awaitingTap = false;
    if (this.gestureDepth === 0) return;
    this.gestureDepth = 0;
    this.options.afterGesture(() => this.flush());
  }

  touchEnded(): void {
    if (this.gestureDepth === 0) return;
    if (!this.options.touchWindow) {
      this.gestureEnded();
      return;
    }
    this.awaitingTap = true;
    const touch = ++this.touchGeneration;
    this.options.touchWindow(() => {
      if (this.awaitingTap && touch === this.touchGeneration) this.gestureEnded();
    });
  }

  clicked(): void {
    if (this.awaitingTap) this.gestureEnded();
  }

  gestureCancelled(): void {
    this.gestureEnded();
  }

  focusLeft(): void {
    if (this.gestureDepth > 0) return;
    this.flush();
  }

  private flush(): void {
    if (!this.renderPending) return;
    this.renderPending = false;
    this.options.render();
  }
}
