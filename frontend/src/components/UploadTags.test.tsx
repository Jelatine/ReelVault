import { MantineProvider } from '@mantine/core'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { useState } from 'react'
import { afterEach, beforeAll, expect, test, vi } from 'vitest'
import UploadTags from './UploadTags'

vi.mock('../lib/queries', () => ({
  useTags: () => ({ data: ['CityWalk', 'Walking', 'Walk', '旅行'].map(name => ({ name })) }),
}))

beforeAll(() => {
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} })
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener() {}, removeEventListener() {} }))
})
afterEach(cleanup)

function Form() {
  const [tags, setTags] = useState<string[]>([])
  const folderFile = new File([], 'clip.mp4')
  Object.defineProperty(folderFile, 'webkitRelativePath', { value: '旅行/clip.mp4' })
  return <MantineProvider>
    <UploadTags files={[folderFile, new File([], '旅行-WALK.mp4')]} value={tags} onChange={setTags} />
  </MantineProvider>
}

test('suggests each matching folder or filename tag once and hides selected tags', () => {
  render(<Form />)
  expect(screen.getAllByRole('button').map(button => button.textContent)).toEqual(['+ Walk', '+ 旅行'])
  fireEvent.click(screen.getByText('+ 旅行'))
  expect(screen.queryByText('+ 旅行')).toBeNull()
  expect(screen.getByText('旅行')).toBeTruthy()
})

test('search ranks exact and prefix matches first and accepts existing or new tags', async () => {
  render(<Form />)
  const input = screen.getByLabelText('上传视频标签', { selector: 'input' })
  fireEvent.click(input)
  input.focus()
  fireEvent.input(input, { inputType: 'insertText', target: { value: 'walk' } })
  const options = await screen.findAllByRole('option')
  expect(options.map(option => option.textContent)).toEqual(['Walk', 'Walking', 'CityWalk'])
  fireEvent.click(options[0])
  expect(screen.queryByText('+ Walk')).toBeNull()
  fireEvent.input(input, { inputType: 'insertText', target: { value: '夜景' } })
  fireEvent.keyDown(input, { key: 'Enter' })
  expect(screen.getByText('夜景')).toBeTruthy()
})
