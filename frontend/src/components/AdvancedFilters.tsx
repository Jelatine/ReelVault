import { useTranslation } from 'react-i18next'
import { tr } from '../lib/i18n'
import { Accordion, Button, Checkbox, Group, NumberInput, Select, SimpleGrid, TextInput } from '@mantine/core'
import { useSearchParams } from 'react-router-dom'
import { useFolders, useTags } from '../lib/queries'
import { FILTER_KEYS } from '../lib/filters'

export default function AdvancedFilters() {
  useTranslation()

  const [params, setParams] = useSearchParams()
  const folders = useFolders()
  const tags = useTags()
  const set = (key: string, value: string | null) => {
    const next = new URLSearchParams(params)
    if (value) next.set(key, value)
    else next.delete(key)
    next.delete('page')
    setParams(next)
  }
  const number = (key: string, label: string, unit: number = 1) => (
    <NumberInput key={key} label={label} min={0} value={params.has(key) ? Number(params.get(key)) / unit : ''}
      onChange={(value) => {
        const numeric = Number(value) * unit
        const bound = unit === 1 ? numeric : (key.endsWith('min') ? Math.ceil(numeric) : Math.floor(numeric))
        set(key, value === '' ? null : String(bound))
      }} />
  )
  const date = (key: string, label: string) => (
    <TextInput key={key} type="date" label={label} value={(params.get(key) ?? '').slice(0, 10)}
      onChange={(event) => {
        const value = event.currentTarget.value
        set(key, value ? `${value}T${key.endsWith('before') ? '23:59:59.999' : '00:00:00'}Z` : null)
      }} />
  )
  const labels = {
    duration_min: tr('最短时长（秒）'), duration_max: tr('最长时长（秒）'),
    size_min: tr('最小文件（MiB）'), size_max: tr('最大文件（MiB）'),
    created_after: tr('上传日期起（UTC）'), created_before: tr('上传日期止（UTC）'),
    captured_after: tr('拍摄日期起（UTC）'), captured_before: tr('拍摄日期止（UTC）'),
    codec: tr('视频编码'), format: tr('格式'), resolution: tr('分辨率 / 方向'), include_children: tr('包含子文件夹'),
  }
  const minimumRating = Number(params.get('rating_min'))
  const favorite = params.get('favorite') === 'true'
  const active = FILTER_KEYS.filter(key => params.has(key))
  const count = active.length + Number(!!minimumRating) + Number(favorite)
  return (
    <>
    {count > 0 && <Group gap="xs">
      {!!minimumRating && <Button size="compact-xs" radius="xl" variant="light" onClick={() => set('rating_min', null)}>{tr('{{v0}} 星及以上', { v0: minimumRating })} ×</Button>}
      {favorite && <Button size="compact-xs" radius="xl" variant="light" onClick={() => set('favorite', null)}>{tr('收藏')} ×</Button>}
      {active.map(key => {
        const raw = params.get(key)!
        const value = key.startsWith('size_') ? Number((Number(raw) / 1048576).toFixed(3))
          : key.includes('_before') || key.includes('_after') ? raw.slice(0, 10)
          : raw === 'portrait' ? tr('竖屏') : raw === 'landscape' ? tr('横屏') : raw
        return <Button key={key} size="compact-xs" radius="xl" variant="light" onClick={() => set(key, null)}>
          {labels[key]} {key !== 'include_children' && value} ×
        </Button>
      })}</Group>}
    <Accordion variant="contained" defaultValue={count ? 'filters' : null}>
      <Accordion.Item value="filters">
        <Accordion.Control>{tr("高级筛选")}{count ? tr('（{{count}}）', { count }) : ''}</Accordion.Control>
        <Accordion.Panel>
          <Group mb="sm">
            <Select aria-label={tr("按评分筛选")} placeholder={tr("全部评分")} clearable w={180} value={minimumRating ? String(minimumRating) : null}
              data={[1, 2, 3, 4, 5].map((n) => ({ value: String(n), label: tr("{{v0}} 星及以上", { v0: n }) }))}
              onChange={(value) => set("rating_min", value)} />
            <Button variant={favorite ? "filled" : "default"} onClick={() => set("favorite", favorite ? null : "true")}>{tr("收藏")}</Button>
          </Group>
          <SimpleGrid cols={{ base: 1, sm: 2, lg: 4 }}>
            {number('duration_min', labels.duration_min)}
            {number('duration_max', labels.duration_max)}
            {number('size_min', labels.size_min, 1024 * 1024)}
            {number('size_max', labels.size_max, 1024 * 1024)}
            <Select label={labels.resolution} clearable value={params.get('resolution')}
              data={[
                { value: '4k', label: tr("4K 及以上") }, { value: '1080p', label: tr("1080p 及以上") },
                { value: '720p', label: tr("720p 及以上") }, { value: 'portrait', label: tr("竖屏") },
                { value: 'landscape', label: tr("横屏") },
              ]} onChange={(value) => set('resolution', value)} />
            <TextInput label={labels.codec} placeholder="h264 / hevc / av1" value={params.get('codec') ?? ''}
              onChange={(event) => set('codec', event.currentTarget.value || null)} />
            <Select label={labels.format} clearable value={params.get('format')}
              data={['mp4', 'mov', 'mkv', 'webm', 'avi', 'm4v', 'mpegts']}
              onChange={(value) => set('format', value)} />
            <Select label={tr("标签")} searchable clearable value={params.get('tag')}
              data={(tags.data ?? []).map((tag) => tag.name)} onChange={(value) => set('tag', value)} />
            {date('created_after', labels.created_after)}
            {date('created_before', labels.created_before)}
            {date('captured_after', labels.captured_after)}
            {date('captured_before', labels.captured_before)}
            <Select label={tr("所在文件夹")} value={params.get('folder') ?? 'all'} searchable allowDeselect={false}
              data={[
                { value: 'all', label: tr("全部视频") }, { value: 'root', label: tr("未分类") },
                ...(folders.data ?? []).map((folder) => ({ value: String(folder.id), label: folder.name })),
              ]} onChange={(value) => set('folder', value)} />
          </SimpleGrid>
          <Group mt="sm" justify="space-between">
            <Checkbox label={labels.include_children} checked={params.get('include_children') === 'true'}
              onChange={(event) => set('include_children', event.currentTarget.checked ? 'true' : null)} />
            <Button variant="subtle" onClick={() => {
              const next = new URLSearchParams(params)
              for (const key of [...FILTER_KEYS, 'rating_min', 'favorite', 'folder', 'tag', 'page']) next.delete(key)
              setParams(next)
            }}>{tr("清除筛选")}</Button>
          </Group>
        </Accordion.Panel>
      </Accordion.Item>
    </Accordion>
    </>
  )
}
