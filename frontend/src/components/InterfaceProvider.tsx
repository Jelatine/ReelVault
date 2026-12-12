import { createTheme, MantineProvider } from '@mantine/core'
import type { PropsWithChildren } from 'react'
import { useTranslation } from 'react-i18next'
import { tr } from '../lib/i18n'

export default function InterfaceProvider({ children }: PropsWithChildren) {
  useTranslation()
  const theme = createTheme({
    primaryColor: 'violet',
    defaultRadius: 'md',
    radius: { md: '0.5rem', lg: '0.75rem' },
    colors: {
      violet: ['#f3f1ff', '#e6e2ff', '#cfc6ff', '#b5a5ff', '#9a84ff', '#7c5cfc', '#6846e5', '#5839c7', '#492fa6', '#392581'],
    },
    fontFamily: '-apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", "Hiragino Sans GB", "Microsoft YaHei", sans-serif',
    components: { CloseButton: { defaultProps: { 'aria-label': tr('关闭') } } },
  })
  return <MantineProvider theme={theme} defaultColorScheme="auto">{children}</MantineProvider>
}
