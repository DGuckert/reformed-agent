import { PassThrough } from 'stream'

import type * as Ink from '@hermes/ink'
import { renderSync, useStdout } from '@hermes/ink'
import React from 'react'
import { describe, expect, it, vi } from 'vitest'

import { getInputSelection } from '../app/inputSelectionStore.js'
import { type InputDraft, offsetFromPosition, TextInput, type TextInputMouseApi } from '../components/textInput.js'
import { composerPromptWidth, cursorLayout, inputVisualHeight, stableComposerColumns } from '../lib/inputMetrics.js'

vi.mock('@hermes/ink', async importOriginal => ({
  ...(await importOriginal<typeof Ink>()),
  useStdout: vi.fn()
}))

it.each([false, true])('keeps edits, selection and equal-length history replacements in sync (TTY %s)', async isTTY => {
  const stdin = Object.assign(new PassThrough(), {
    isTTY: true,
    ref: vi.fn(),
    setRawMode: vi.fn(),
    unref: vi.fn()
  })

  const stdout = Object.assign(new PassThrough(), { columns: 80, isTTY, rows: 20 })
  const write = vi.spyOn(stdout, 'write')
  const output = stdout as unknown as NodeJS.WriteStream
  vi.mocked(useStdout).mockReturnValue({ stdout: output, write: data => output.write(data) })

  const mouseApiRef = { current: null as null | TextInputMouseApi }
  const onChange = vi.fn<(draft: InputDraft) => void>()
  const onSubmit = vi.fn()
  const input = (draft: InputDraft) => React.createElement(TextInput, { draft, mouseApiRef, onChange, onSubmit })
  const changed = (text: string) => vi.waitFor(() => expect(onChange).toHaveBeenLastCalledWith({ local: true, text }))

  const instance = renderSync(input({ text: 'abc' }), {
    patchConsole: false,
    stderr: new PassThrough() as NodeJS.WriteStream,
    stdin: stdin as unknown as NodeJS.ReadStream,
    stdout: output
  })

  const echo = (index: number) => instance.rerender(input(onChange.mock.calls[index]![0]))

  try {
    await vi.waitFor(() => expect(getInputSelection()?.value).toBe('abc'))
    instance.rerender(input({ text: 'xyz' }))
    await vi.waitFor(() => expect(getInputSelection()?.value).toBe('xyz'))
    stdin.write('d')
    await changed('xyzd')
    stdin.write('e')
    await changed('xyzde')
    stdin.write('\x7f')
    await changed('xyzd')
    expect(write.mock.calls.some(([data]) => data === '\b \b')).toBe(isTTY)
    stdin.write('f')
    await changed('xyzdf')
    echo(0)
    echo(1)
    await new Promise<void>(resolve => setImmediate(resolve))
    expect(getInputSelection()).toMatchObject({ end: 5, start: 5, value: 'xyzdf' })
    echo(2)
    echo(3)
    mouseApiRef.current!.startAtBeginning()
    mouseApiRef.current!.dragAt(0, 2)
    await vi.waitFor(() => expect(getInputSelection()).toMatchObject({ end: 2, start: 0, value: 'xyzdf' }))
    stdin.write('p')
    await changed('pzdf')
    echo(4)
    instance.rerender(input({ text: 'wxyz' }))
    await vi.waitFor(() => expect(getInputSelection()?.value).toBe('wxyz'))
    stdin.write('g')
    await changed('wxyzg')
    stdin.write('h')
    await changed('wxyzgh')
    stdin.write('\x7f')
    await changed('wxyzg')
    // The parent batches the three edits, then history selects the intermediate value.
    echo(7)
    await new Promise<void>(resolve => setImmediate(resolve))
    instance.rerender(input({ text: 'wxyzgh' }))
    await vi.waitFor(() => expect(getInputSelection()?.value).toBe('wxyzgh'))
    stdin.write('i')
    await changed('wxyzghi')
    stdin.write('\r')
    await vi.waitFor(() => expect(onSubmit).toHaveBeenCalledWith('wxyzghi'))
  } finally {
    instance.unmount()
    instance.cleanup()
  }

  expect(mouseApiRef.current).toBeNull()
})

describe('cursorLayout — word-wrap parity with wrap-ansi', () => {
  it('places cursor mid-line at its column', () => {
    expect(cursorLayout('hello world', 6, 40)).toEqual({ column: 6, line: 0 })
  })

  it('places cursor at end of a non-full line', () => {
    expect(cursorLayout('hi', 2, 10)).toEqual({ column: 2, line: 0 })
  })

  it('wraps to next line when cursor lands exactly at the right edge', () => {
    // 8 chars on an 8-col line: text fills the row exactly; the cursor's
    // inverted-space cell overflows to col 0 of the next row.
    expect(cursorLayout('abcdefgh', 8, 8)).toEqual({ column: 0, line: 1 })
  })

  it('moves words across wrap boundaries instead of splitting them', () => {
    // With wordWrap:true, "hello wor" at cols=8 is "hello \nwor" rather
    // than "hello wo\nr".
    expect(cursorLayout('hello wo', 8, 8)).toEqual({ column: 0, line: 1 })
    expect(cursorLayout('hello wor', 9, 8)).toEqual({ column: 3, line: 1 })
    expect(cursorLayout('hello worl', 10, 8)).toEqual({ column: 4, line: 1 })
    expect(cursorLayout('hello world', 11, 8)).toEqual({ column: 5, line: 1 })
  })

  it('wraps the next word instead of splitting it at the right edge', () => {
    const text = 'hello world baby chickens are so cool its really rainy outside but wish'

    expect(cursorLayout(text, text.length, 70)).toEqual({ column: 4, line: 1 })
    expect(inputVisualHeight(text, 70)).toBe(2)
  })

  it('honours explicit newlines', () => {
    expect(cursorLayout('one\ntwo', 5, 40)).toEqual({ column: 1, line: 1 })
    expect(cursorLayout('one\ntwo', 4, 40)).toEqual({ column: 0, line: 1 })
  })

  it('does not wrap when cursor is before the right edge', () => {
    expect(cursorLayout('abcdefg', 7, 8)).toEqual({ column: 7, line: 0 })
  })
})

describe('input metrics helpers', () => {
  it('computes visual height from the wrapped cursor line', () => {
    expect(inputVisualHeight('abcdefgh', 8)).toBe(2)
    expect(inputVisualHeight('one\ntwo', 40)).toBe(2)
  })

  it('counts the prompt gap as its own cell', () => {
    expect(composerPromptWidth('>')).toBe(2)
    expect(composerPromptWidth('❯')).toBe(2)
    expect(composerPromptWidth('Ψ >')).toBe(4)
  })

  it('reserves gutters on wide panes without starving narrow composer width', () => {
    expect(stableComposerColumns(100, 3)).toBe(93)
    expect(stableComposerColumns(100, 5)).toBe(91)
    expect(stableComposerColumns(10, 3)).toBe(5)
    expect(stableComposerColumns(6, 3)).toBe(1)
  })
})

describe('offsetFromPosition — word-wrap inverse of cursorLayout', () => {
  it('returns 0 for empty input', () => {
    expect(offsetFromPosition('', 0, 0, 10)).toBe(0)
  })

  it('maps clicks within a single line', () => {
    expect(offsetFromPosition('hello', 0, 3, 40)).toBe(3)
  })

  it('maps clicks past end to value length', () => {
    expect(offsetFromPosition('hi', 0, 10, 40)).toBe(2)
  })

  it('maps clicks on a wrapped second row at cols boundary', () => {
    // Long words still hard-wrap when there is no word boundary.
    expect(offsetFromPosition('abcdefghij', 1, 0, 8)).toBe(8)
  })

  it('maps clicks on a word-wrapped second row', () => {
    // "hello world" at cols=8 wraps to "hello \nworld".
    expect(offsetFromPosition('hello world', 1, 0, 8)).toBe(6)
    expect(offsetFromPosition('hello world', 1, 3, 8)).toBe(9)
  })

  it('maps clicks on the moved final word', () => {
    const text = 'hello world baby chickens are so cool its really rainy outside but wish'

    expect(offsetFromPosition(text, 1, 0, 70)).toBe(text.indexOf('wish'))
    expect(offsetFromPosition(text, 1, 3, 70)).toBe(text.indexOf('wish') + 3)
  })

  it('maps clicks past a \\n into the target line', () => {
    expect(offsetFromPosition('one\ntwo', 1, 2, 40)).toBe(6)
  })
})
