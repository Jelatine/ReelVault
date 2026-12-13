export const VIDEO_EXTENSIONS = [
  '.mp4',
  '.m4v',
  '.mov',
  '.mkv',
  '.webm',
  '.avi',
  '.wmv',
  '.flv',
  '.ts',
  '.m2ts',
  '.mts',
  '.mpg',
  '.mpeg',
  '.3gp',
  '.ogv',
] as const

/** HTML `<input accept>` — wildcards and extensions are both valid. */
export const VIDEO_ACCEPT = ['video/*', '.mkv', '.avi', '.wmv', '.flv', '.ts', '.m2ts', '.mts'].join(',')

/**
 * Mantine Dropzone / react-dropzone accept map.
 * Keys must be MIME types; extensions belong in the value arrays.
 */
export const VIDEO_DROPZONE_ACCEPT = { 'video/*': [...VIDEO_EXTENSIONS] }
