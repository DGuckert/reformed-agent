import { type ScrollBoxHandle, useStdout } from '@hermes/ink'
import {
  type RefObject,
  useCallback,
  useDeferredValue,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore
} from 'react'

const ESTIMATE = 4
// Overscan was 40 (= viewport) which is way more than needed when heights
// are well-estimated.  Cutting in half saves ~20 mounted items per scroll
// edge → smaller fiber tree → less buffer-compose work per frame.  HN/CC
// dev (https://news.ycombinator.com/item?id=46699072) confirmed GC pressure
// from large JSX trees was their main perf issue post-rewrite.
const OVERSCAN = 20
// Hard cap on mounted items.  Was 260; profiling showed ~23k live Yoga
// nodes during sustained PageUp catch-up (renderer p99=106ms).  The
// viewport+2*overscan = 80 rows of needed coverage = ~25 items at avg 3
// rows/item, so 120 leaves >4× headroom and never blanks the viewport
// even when items are tiny.
const MAX_MOUNTED = 120
const COLD_START = 30
// Tightest safe scrollTop bin for the useSyncExternalStore snapshot. Small
// wheel ticks that don't cross a bin short-circuit React's commit entirely;
// Ink keeps painting via ScrollBox.forceRender + direct scrollTop reads.
// Half of OVERSCAN keeps ≥20 rows of cushion before the mounted range
// would actually need to shift.
const QUANTUM = OVERSCAN >> 1
// Renders to keep the mount range frozen after width change (heights scaled
// but not yet re-measured). Render #1 skips measurement so pre-resize Yoga
// doesn't poison the scaled cache; render #2's useLayoutEffect captures
// post-resize heights; render #3 recomputes range with accurate data.
const FREEZE_RENDERS = 2
// Cap on NEW items mounted per commit when scrolling fast. Without this,
// a single PageUp into unmeasured territory mounts ~190 rows with
// PESSIMISTIC=1 coverage — each row running marked lexer + syntax
// highlighting for ~3ms = ~600ms sync block. Sliding toward the target
// over several commits keeps per-commit mount cost bounded.  Tightened
// from 25 → 12: each new item adds ~100 fibers / Yoga nodes, and a
// 25-item commit was the dominant contributor to the 100ms+ p99 frames.
const SLIDE_STEP = 12

const NOOP = () => {}

const upperBound = (arr: ArrayLike<number>, target: number, length = arr.length) => {
  let lo = 0
  let hi = length

  while (lo < hi) {
    const mid = (lo + hi) >> 1

    arr[mid]! <= target ? (lo = mid + 1) : (hi = mid)
  }

  return lo
}

export const shouldSetVirtualClamp = ({
  itemCount,
  liveTailActive = false,
  sticky,
  viewportHeight
}: {
  itemCount: number
  liveTailActive?: boolean
  sticky: boolean
  viewportHeight: number
}) => itemCount > 0 && viewportHeight > 0 && !sticky && !liveTailActive

export const ensureVirtualItemHeight = (
  heights: Map<string, number>,
  key: string,
  index: number,
  estimate: number,
  estimateHeight?: (index: number, key: string) => number
) => {
  const cached = heights.get(key)

  if (cached !== undefined) {
    return Math.max(1, Math.floor(cached))
  }

  const seeded = Math.max(1, Math.floor(estimateHeight?.(index, key) ?? estimate))
  heights.set(key, seeded)

  return seeded
}

export function useVirtualHistory(
  scrollRef: RefObject<ScrollBoxHandle | null>,
  items: readonly { key: string }[],
  columns: number,
  {
    estimate = ESTIMATE,
    estimateHeight,
    heightCache,
    liveTailActive = false,
    overscan = OVERSCAN,
    maxMounted = MAX_MOUNTED,
    coldStartCount = COLD_START
  }: VirtualHistoryOptions = {}
) {
  const { stdout } = useStdout()
  const nodes = useRef(new Map<string, unknown>())

  const [layout, setLayout] = useState(() => ({
    columns,
    heights: heightCache ?? new Map<string, number>()
  }))

  const { heights } = layout

  if (columns !== layout.columns || (heightCache && heightCache !== heights)) {
    // A restored width already has measurements. Only scale an unkeyed cache.
    const next = heightCache ?? new Map<string, number>()

    if (!heightCache && columns > 0 && layout.columns > 0) {
      for (const [key, h] of heights) {
        next.set(key, Math.max(1, Math.round(h * layout.columns / columns)))
      }
    }

    setLayout({ columns, heights: next })
  }

  const committedHeights = useRef(heights)
  const refs = useRef(new Map<string, (el: unknown) => void>())

  const frame = useRef({
    columns,
    freeze: 0,
    range: null as null | readonly [number, number],
    top: 0
  })

  // Keep the last committed range for fast pans and the first two resize frames.
  // A speculative render must not consume either frame.
  const readViewport = useMemo(() => {
    const read = () => {
      const s = scrollRef.current
      const previous = frame.current
      const resized = columns !== previous.columns && columns > 0 && previous.columns > 0

      return {
        freeze: resized ? FREEZE_RENDERS : previous.freeze,
        pendingDelta: s?.getPendingDelta() ?? 0,
        previous,
        recentManual: !!s && Date.now() - s.getLastManualScrollAt() < 1200,
        sticky: s?.isSticky() ?? true,
        top: Math.max(0, s?.getScrollTop() ?? 0),
        vp: Math.max(0, s?.getViewportHeight() ?? 0)
      }
    }

    let saved: ReturnType<typeof read> | undefined

    return () => {
      const view = read()

      if (
        !saved ||
        saved.freeze !== view.freeze ||
        saved.top !== view.top ||
        saved.pendingDelta !== view.pendingDelta ||
        saved.sticky !== view.sticky ||
        saved.recentManual !== view.recentManual ||
        saved.vp !== view.vp ||
        saved.previous.top !== view.previous.top ||
        saved.previous.range?.[0] !== view.previous.range?.[0] ||
        saved.previous.range?.[1] !== view.previous.range?.[1]
      ) {
        saved = view
      }

      return saved
    }
  }, [columns, scrollRef])

  const subscribe = useCallback((notify: () => void) => {
    const s = scrollRef.current

    if (!s) {
      return NOOP
    }

    const bin = () => {
      const target = Math.floor(Math.max(0, s.getScrollTop() + s.getPendingDelta()) / QUANTUM)

      return s.isSticky() ? ~target : target
    }

    let last = bin()
    let height = s.getViewportHeight()

    const sync = () => {
      const next = bin()
      const vp = s.getViewportHeight()

      if (last !== next || height !== vp) {
        last = next
        height = vp
        notify()
      }
    }

    // Ink updates the viewport in its resize microtask, without a scroll event.
    const resize = () => queueMicrotask(sync)
    const unsubscribe = s.subscribe(sync)
    stdout?.on('resize', resize)

    return () => {
      stdout?.off('resize', resize)
      unsubscribe()
    }
  }, [scrollRef, stdout])

  const { freeze, pendingDelta, previous, recentManual, sticky, top, vp } =
    useSyncExternalStore(subscribe, readViewport, readViewport)

  const target = Math.max(0, top + pendingDelta)
  const n = items.length
  const frozenRange = freeze > 0 && previous.range && previous.range[0] < n ? previous.range : null

  useEffect(() => {
    const keep = new Set(items.map(i => i.key))

    for (const key of heights.keys()) {
      if (!keep.has(key)) {
        heights.delete(key)
        nodes.current.delete(key)
        refs.current.delete(key)
      }
    }
  }, [heights, items])

  // Recompute only after a measurement, a layout change or a different list.
  // Replacing a capped history can change all the keys without changing its length.
  const offsets = useMemo(() => {
    const arr = new Float64Array(items.length + 1)

    for (let i = 0; i < items.length; i++) {
      arr[i + 1] = arr[i]! + ensureVirtualItemHeight(layout.heights, items[i]!.key, i, estimate, estimateHeight)
    }

    return arr
  }, [estimate, estimateHeight, items, layout])

  const total = offsets[n] ?? 0
  let start = 0
  let end = n

  if (frozenRange) {
    start = frozenRange[0]
    end = Math.min(frozenRange[1], n)
  } else if (n > 0) {
    if (vp <= 0) {
      start = Math.max(0, n - coldStartCount)
    } else if (sticky && !recentManual) {
      const budget = vp + overscan
      start = n

      while (start > 0 && total - offsets[start - 1]! < budget) {
        start--
      }
    } else {
      // User scrolled up. Span [committed..target] so every drain frame is
      // covered. Claude-code caps the span at 3×viewport so pendingDelta
      // growing unbounded (MX Master free-spin) doesn't blow the mount
      // budget; the clamp (setClampBounds) shows edge-of-mounted content
      // during catch-up.
      const MAX_SPAN = vp * 3
      const rawLo = Math.min(top, target)
      const rawHi = Math.max(top, target)
      const span = rawHi - rawLo
      const clampedLo = span > MAX_SPAN ? (pendingDelta < 0 ? rawHi - MAX_SPAN : rawLo) : rawLo
      const clampedHi = clampedLo + Math.min(span, MAX_SPAN)
      const lo = Math.max(0, clampedLo - overscan)
      const hi = clampedHi + vp + overscan

      // Binary search — offsets is monotone. Linear walk was O(n) at n=10k+,
      // ~2ms per render during scroll.
      start = Math.max(0, Math.min(n - 1, upperBound(offsets, lo, n + 1) - 1))
      end = Math.max(start + 1, Math.min(n, upperBound(offsets, hi, n + 1)))
    }
  }

  if (end - start > maxMounted) {
    sticky ? (start = Math.max(0, end - maxMounted)) : (end = Math.min(n, start + maxMounted))
  }

  // The offset table already contains every measured or estimated row height.
  if (n > 0 && vp > 0 && !frozenRange) {
    const needed = vp + 2 * overscan

    if (sticky) {
      const minStart = Math.max(0, end - maxMounted)

      while (start > minStart && offsets[end]! - offsets[start]! < needed) {
        start--
      }
    } else {
      const maxEnd = Math.min(n, start + maxMounted)

      while (end < maxEnd && offsets[end]! - offsets[start]! < needed) {
        end++
      }
    }
  }

  // Slide cap: limit how many NEW items mount this commit. Gates on scroll
  // VELOCITY (|scrollTop delta since last commit| + |pendingDelta| >
  // 2×viewport — key-repeat PageUp moves ~viewport/2 per press). Covers
  // both scrollBy (pendingDelta) and scrollTo (direct write). Normal single
  // PageUp skips this; the clamp holds the viewport at the mounted edge
  // during catch-up so there's no blank screen. Only caps range GROWTH;
  // shrinking is unbounded.
  if (!sticky && !frozenRange && previous.range && previous.range[0] < n && vp > 0) {
    const velocity = Math.abs(top - previous.top) + Math.abs(pendingDelta)

    // A jump to a disjoint range must mount its destination on the first event.
    if (velocity > vp * 2 && end > previous.range[0] && start < previous.range[1]) {
      const [pS, pE] = previous.range

      start = Math.max(start, pS - SLIDE_STEP)
      end = Math.min(end, pE + SLIDE_STEP)

      // A large jump past the capped end can invert (start > end); mount
      // SLIDE_STEP items from the new start so the viewport isn't blank
      // during catch-up.
      if (start > end) {
        end = Math.min(start + SLIDE_STEP, n)
      }
    }
  }

  useLayoutEffect(() => {
    committedHeights.current = heights
    frame.current = {
      columns,
      freeze: Math.max(0, freeze - 1),
      range: frozenRange ?? [start, end],
      top
    }
  })

  // Time-slice range growth via useDeferredValue. Urgent render keeps Ink
  // painting with the OLD range (all memo hits, fast); deferred render
  // transitions to the NEW range (fresh mounts: Md, syntax highlight) in a
  // non-blocking background commit. The clamp (setClampBounds) pins the
  // viewport to the mounted edge so there's no visual artifact from the
  // deferred range lagging briefly. Only deferral range GROWTH — shrinking
  // is cheap (unmount = remove fiber, no parse).
  const dStart = useDeferredValue(start)
  const dEnd = useDeferredValue(end)
  let effStart = start < dStart ? dStart : start
  let effEnd = end > dEnd ? dEnd : end

  // Inverted range (large jump with deferred value lagging) or sticky snap
  // (scrollToBottom needs the tail mounted NOW so maxScroll lands on content,
  // not bottomSpacer) — skip deferral.
  if (effStart > effEnd || sticky) {
    effStart = start
    effEnd = end
  }

  // Scrolling DOWN — bypass effEnd deferral so the tail mounts immediately.
  // Without this, the clamp holds scrollTop short of the real bottom and
  // the user feels "stuck before bottom". effStart stays deferred so scroll-
  // UP keeps time-slicing (older messages parse on mount).
  if (pendingDelta > 0) {
    effEnd = end
  }

  // Final O(viewport) enforcement. Deferred+bypass combinations above can
  // leak: during sustained PageUp, concurrent mode interleaves dStart updates
  // with effEnd=end bypasses across commits and the effective window drifts
  // wider than either bound alone. Trim the far edge by viewport position
  // (not pendingDelta direction — that flips mid-settle under concurrent
  // scheduling and yanks scrollTop).
  if (effEnd - effStart > maxMounted && vp > 0) {
    const mid = (offsets[effStart]! + offsets[effEnd]!) / 2

    if (top < mid) {
      effEnd = effStart + maxMounted
    } else {
      effStart = effEnd - maxMounted
    }
  }

  const measureRef = useCallback((key: string) => {
    let fn = refs.current.get(key)

    if (!fn) {
      fn = (el: unknown) => {
        if (el) {
          nodes.current.set(key, el)

          return
        }

        // Measure-at-unmount: the yogaNode is still valid here (reconciler
        // calls ref(null) before removeChild → freeRecursive), so we grab
        // the final height before WASM release. Without this, items
        // scrolled out during fast pan keep a stale estimate in heightCache
        // and offset math drifts until the next mount/remount cycle.
        const existing = nodes.current.get(key) as MeasuredNode | undefined
        const h = Math.ceil(existing?.yogaNode?.getComputedHeight?.() ?? 0)

        if (h > 0 && committedHeights.current.get(key) !== h) {
          committedHeights.current.set(key, h)
          setLayout(current => ({ ...current }))
        }

        nodes.current.delete(key)
      }

      refs.current.set(key, fn)
    }

    return fn
  }, [])

  useLayoutEffect(() => {
    const s = scrollRef.current
    let heightDirty = false

    // Give the renderer the mounted-row coverage for passive scroll clamping.
    // Clamp MUST use the EFFECTIVE (deferred) range, not the immediate one.
    // During fast scroll, immediate [start,end] may already cover the new
    // scrollTop position, but children still render at the deferred range.
    // If clamp used immediate bounds, render-node-to-output's drain-gate
    // would drain past the deferred children's span → viewport lands in
    // spacer → white flash.
    if (s && shouldSetVirtualClamp({ itemCount: n, liveTailActive, sticky, viewportHeight: vp })) {
      const effTopSpacer = offsets[effStart] ?? 0
      const effBottom = offsets[effEnd] ?? total
      // At effEnd=n there's no bottomSpacer — use Infinity so render-node-
      // to-output's own Math.min(cur, maxScroll) governs. Using offsets[n]
      // here would bake in heightCache (one render behind Yoga), and during
      // streaming the tail item's cached height lags its real height —
      // sticky-break would then clamp below the real max and push
      // streaming text off-viewport.
      const clampMin = effStart === 0 ? 0 : effTopSpacer
      const clampMax = effEnd === n ? Infinity : Math.max(effTopSpacer, effBottom - vp)

      s.setClampBounds(clampMin, clampMax)
    } else {
      s?.setClampBounds(undefined, undefined)
    }

    if (freeze < FREEZE_RENDERS) {
      for (let i = effStart; i < effEnd; i++) {
        const k = items[i]?.key

        if (!k) {
          continue
        }

        const h = Math.ceil((nodes.current.get(k) as MeasuredNode | undefined)?.yogaNode?.getComputedHeight?.() ?? 0)

        if (h > 0 && heights.get(k) !== h) {
          heights.set(k, h)
          heightDirty = true
        }
      }
    }

    if (heightDirty) {
      setLayout({ columns, heights })
    }
  }, [columns, effEnd, effStart, freeze, heights, items, liveTailActive, n, offsets, scrollRef, sticky, total, vp])

  return {
    bottomSpacer: Math.max(0, total - (offsets[effEnd] ?? total)),
    end: effEnd,
    measureRef,
    offsets,
    start: effStart,
    topSpacer: offsets[effStart] ?? 0
  }
}

interface MeasuredNode {
  yogaNode?: { getComputedHeight?: () => number } | null
}

interface VirtualHistoryOptions {
  coldStartCount?: number
  estimate?: number
  estimateHeight?: (index: number, key: string) => number
  heightCache?: Map<string, number>
  liveTailActive?: boolean
  maxMounted?: number
  overscan?: number
}
