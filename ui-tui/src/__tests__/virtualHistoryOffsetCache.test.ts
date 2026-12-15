import { PassThrough } from 'stream'

import { Box, renderSync, ScrollBox, type ScrollBoxHandle, Text } from '@hermes/ink'
import React, { useLayoutEffect, useRef } from 'react'
import { describe, expect, it, vi } from 'vitest'

import { useVirtualHistory } from '../hooks/useVirtualHistory.js'

interface Item {
  height: number
  key: string
}

interface Exposed {
  scroll: ScrollBoxHandle | null
  virtualHistory: ReturnType<typeof useVirtualHistory>
}

const delay = (ms: number) => new Promise(resolve => setTimeout(resolve, ms))

const makeStreams = () => {
  const stdout = new PassThrough()
  const stdin = new PassThrough()
  const stderr = new PassThrough()

  Object.assign(stdout, { columns: 80, isTTY: false, rows: 20 })
  Object.assign(stdin, { isTTY: false })
  Object.assign(stderr, { isTTY: false })
  stdout.on('data', () => {})

  return { stderr, stdin, stdout }
}

const mountedSpan = (items: readonly Item[], virtualHistory: ReturnType<typeof useVirtualHistory>) => {
  let height = 0

  for (let index = virtualHistory.start; index < virtualHistory.end; index++) {
    height += items[index]?.height ?? 0
  }

  return { bottom: virtualHistory.topSpacer + height, top: virtualHistory.topSpacer }
}

const viewportIsMounted = (items: readonly Item[], virtualHistory: ReturnType<typeof useVirtualHistory>, scroll: ScrollBoxHandle) => {
  const span = mountedSpan(items, virtualHistory)
  const top = scroll.getScrollTop()
  const bottom = top + scroll.getViewportHeight()

  return top >= span.top && bottom <= span.bottom
}

function Harness({
  columns = 80,
  expose,
  height = 10,
  items,
  heightCache
}: {
  columns?: number
  expose: React.MutableRefObject<Exposed | null>
  height?: number
  items: readonly Item[]
  heightCache?: Map<string, number>
}) {
  const scrollRef = useRef<ScrollBoxHandle | null>(null)

  const virtualHistory = useVirtualHistory(scrollRef, items, columns, {
    heightCache,
    coldStartCount: 16,
    estimateHeight: index => items[index]?.height ?? 1,
    maxMounted: 16,
    overscan: 2
  })

  useLayoutEffect(() => {
    expose.current = { scroll: scrollRef.current, virtualHistory }
  })

  return React.createElement(
    ScrollBox,
    { flexDirection: 'column', height, ref: scrollRef, stickyScroll: true },
    React.createElement(
      Box,
      { flexDirection: 'column', width: '100%' },
      virtualHistory.topSpacer > 0 ? React.createElement(Box, { height: virtualHistory.topSpacer }) : null,
      ...items
        .slice(virtualHistory.start, virtualHistory.end)
        .map(item =>
          React.createElement(
            Box,
            { height: item.height, key: item.key, ref: virtualHistory.measureRef(item.key) },
            React.createElement(Text, null, item.key)
          )
        ),
      virtualHistory.bottomSpacer > 0 ? React.createElement(Box, { height: virtualHistory.bottomSpacer }) : null
    )
  )
}

describe('useVirtualHistory offset cache reuse', () => {
  it('mounts the taller viewport without another scroll', async () => {
    const items = Array.from({ length: 100 }, (_, i) => ({ height: 1, key: String(i) }))
    const expose = { current: null as Exposed | null }
    const streams = makeStreams()
    const view = (height: number) => React.createElement(Harness, { expose, height, items })

    const instance = renderSync(view(4), {
      patchConsole: false,
      stderr: streams.stderr as NodeJS.WriteStream,
      stdin: streams.stdin as NodeJS.ReadStream,
      stdout: streams.stdout as NodeJS.WriteStream
    })

    try {
      await vi.waitFor(() => expect(expose.current?.scroll?.getViewportHeight()).toBe(4))
      const scroll = expose.current!.scroll!
      scroll.scrollTo(35)
      await vi.waitFor(() => expect(viewportIsMounted(items, expose.current!.virtualHistory, scroll)).toBe(true))
      instance.rerender(view(12))
      await vi.waitFor(() => expect(scroll.getViewportHeight()).toBe(12))
      // Ink's useStdout listens to the process stream, including in a custom renderer.
      process.stdout.emit('resize')
      await vi.waitFor(() => expect(viewportIsMounted(items, expose.current!.virtualHistory, scroll)).toBe(true))
      expect(scroll.getScrollTop()).toBe(35)
    } finally {
      instance.unmount()
      instance.cleanup()
    }
  })

  it('restores the measured heights for a previous terminal width without rescaling them', async () => {
    const items = Array.from({ length: 100 }, (_, i) => ({ height: 2, key: String(i) }))
    const wide = new Map([['0', 4]])
    const narrow = new Map([['0', 8]])
    const expose = { current: null as Exposed | null }
    const streams = makeStreams()

    const view = (columns: number, heightCache: Map<string, number>) =>
      React.createElement(Harness, { columns, expose, heightCache, items })

    const instance = renderSync(view(80, wide), {
      patchConsole: false,
      stderr: streams.stderr as NodeJS.WriteStream,
      stdin: streams.stdin as NodeJS.ReadStream,
      stdout: streams.stdout as NodeJS.WriteStream
    })

    try {
      await delay(20)
      instance.rerender(view(40, narrow))
      await delay(20)
      expect(expose.current!.virtualHistory.offsets[1]).toBe(8)
      instance.rerender(view(80, wide))
      await delay(20)
      expect(expose.current!.virtualHistory.offsets[1]).toBe(4)
      expect(viewportIsMounted(items, expose.current!.virtualHistory, expose.current!.scroll!)).toBe(true)
    } finally {
      instance.unmount()
      instance.cleanup()
    }
  })

  it('recomputes offsets after a mounted row height changes', async () => {
    const tall = [
      { height: 6, key: 'a' },
      { height: 6, key: 'b' },
      { height: 6, key: 'c' }
    ]

    const short = tall.map(item => ({ ...item, height: 2 }))
    const expose = { current: null as Exposed | null }
    const streams = makeStreams()

    const instance = renderSync(React.createElement(Harness, { expose, items: tall }), {
      patchConsole: false,
      stderr: streams.stderr as NodeJS.WriteStream,
      stdin: streams.stdin as NodeJS.ReadStream,
      stdout: streams.stdout as NodeJS.WriteStream
    })

    try {
      await delay(20)
      expect(expose.current!.virtualHistory.offsets[tall.length]).toBe(18)

      instance.rerender(React.createElement(Harness, { expose, items: short }))
      await delay(40)

      expect(expose.current!.virtualHistory.offsets[short.length]).toBe(6)
      expect(expose.current!.virtualHistory.bottomSpacer).toBe(0)
    } finally {
      instance.unmount()
      instance.cleanup()
    }
  })

  it.each([800, 1400])('recomputes the mounted range when replacing history with %i rows', async size => {
    const beforeShrink = Array.from({ length: 1400 }, (_, index) => ({ height: 1, key: `old${index}` }))
    const afterShrink = Array.from({ length: size }, (_, index) => ({ height: 7, key: `new${index}` }))
    const expose = { current: null as Exposed | null }
    const streams = makeStreams()

    const instance = renderSync(React.createElement(Harness, { expose, items: beforeShrink }), {
      patchConsole: false,
      stderr: streams.stderr as NodeJS.WriteStream,
      stdin: streams.stdin as NodeJS.ReadStream,
      stdout: streams.stdout as NodeJS.WriteStream
    })

    try {
      await delay(20)
      instance.rerender(React.createElement(Harness, { expose, items: afterShrink }))
      await delay(20)

      const scroll = expose.current!.scroll!
      const transcriptHeight = expose.current!.virtualHistory.offsets[afterShrink.length] ?? 0

      expect(transcriptHeight).toBe(7 * size)
      expect(scroll.getScrollTop()).toBe(transcriptHeight - scroll.getViewportHeight())

      scroll.scrollBy(-1)
      await delay(80)

      expect(scroll.getPendingDelta()).toBe(0)
      expect(viewportIsMounted(afterShrink, expose.current!.virtualHistory, scroll)).toBe(true)

      scroll.scrollTo(175)
      await vi.waitFor(() => {
        expect(scroll.getScrollTop()).toBe(175)
        expect(viewportIsMounted(afterShrink, expose.current!.virtualHistory, scroll)).toBe(true)
      })
    } finally {
      instance.unmount()
      instance.cleanup()
    }
  })
})
