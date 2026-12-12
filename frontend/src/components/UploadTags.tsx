import { Button, Group, Stack, TagsInput, Text, type OptionsFilter } from '@mantine/core'
import { useMemo } from 'react'
import { useTranslation } from 'react-i18next'
import { tr } from '../lib/i18n'
import { useTags } from '../lib/queries'

const maxTags = 100

const searchTags: OptionsFilter = ({ options, search }) => {
  const query = search.trim().toLowerCase()
  if (!query) return options
  const exact = []
  const prefixes = []
  const matches = []
  for (const option of options) {
    if (!('label' in option)) continue
    const name = option.label.toLowerCase()
    if (name === query) exact.push(option)
    else if (name.startsWith(query)) prefixes.push(option)
    else if (name.includes(query)) matches.push(option)
  }
  return [...exact, ...prefixes, ...matches]
}

export default function UploadTags({ files, value, onChange }: {
  files: File[]
  value: string[]
  onChange: (tags: string[]) => void
}) {
  useTranslation()
  const { data } = useTags()
  const names = useMemo(() => data?.map(tag => tag.name) ?? [], [data])
  const recommendations = useMemo(() => {
    const paths = files.map(file => (file.webkitRelativePath || file.name).toLowerCase())
    return names.filter(name => {
      const keyword = name.toLowerCase()
      return paths.some(path => path.includes(keyword))
    })
  }, [files, names])
  const selected = new Set(value.map(name => name.toLowerCase()))
  const available = recommendations.filter(name => !selected.has(name.toLowerCase()))

  return <Stack gap="xs">
    <TagsInput label={tr('上传视频标签')} placeholder={tr('搜索已有标签，或按回车新建')} value={value}
      onChange={onChange} data={names} filter={searchTags} maxTags={maxTags} acceptValueOnBlur={false} />
    {available.length > 0 && value.length < maxTags && <Group gap="xs">
      <Text size="sm" c="dimmed">{tr('推荐标签')}</Text>
      {available.map(name => <Button key={name} size="compact-xs" variant="light" radius="xl"
        onClick={() => onChange([...value, name])}>+ {name}</Button>)}
    </Group>}
  </Stack>
}
