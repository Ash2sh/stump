export type ReaderEngineValue = 'IMAGE_PAGED' | 'REFLOWABLE' | 'NATIVE_DOCUMENT'
export type ProgressModelValue = 'PAGED' | 'LOCATOR'
export type ThumbnailCapabilityValue = 'ANY_PAGE' | 'COVER_ONLY' | 'UPLOAD_ONLY'

export type FormatCapabilitiesLike = {
	defaultReader: ReaderEngineValue | null
	supportsNativeViewer: boolean
	progressModel: ProgressModelValue
	thumbnail: ThumbnailCapabilityValue
	supportsPageAnalysis: boolean
	supportsReadium: boolean
	supportsSearch: boolean
	supportsOpdsPse: boolean
	supportsKoboSync: boolean
}

export type SupportedFormatInfo = {
	id: string
	displayName: string
	extensions: string[]
	uploadExtensions?: string[]
	mimeType: string
	uploadAcceptMimes: string[]
	capabilities: FormatCapabilitiesLike
}

const DISALLOWED_BOOK_UPLOAD_EXTENSIONS = new Set(['zip', 'rar'])

export const UNKNOWN_FORMAT_CAPABILITIES: FormatCapabilitiesLike = {
	defaultReader: null,
	supportsNativeViewer: false,
	progressModel: 'PAGED',
	thumbnail: 'UPLOAD_ONLY',
	supportsPageAnalysis: false,
	supportsReadium: false,
	supportsSearch: false,
	supportsOpdsPse: false,
	supportsKoboSync: false,
}

export const DEFAULT_SUPPORTED_FORMATS: SupportedFormatInfo[] = [
	{
		id: 'epub',
		displayName: 'EPUB',
		extensions: ['epub'],
		uploadExtensions: ['epub'],
		mimeType: 'application/epub+zip',
		uploadAcceptMimes: ['application/epub+zip', 'application/zip'],
		capabilities: {
			defaultReader: 'REFLOWABLE',
			supportsNativeViewer: false,
			progressModel: 'LOCATOR',
			thumbnail: 'COVER_ONLY',
			supportsPageAnalysis: false,
			supportsReadium: true,
			supportsSearch: true,
			supportsOpdsPse: false,
			supportsKoboSync: true,
		},
	},
	{
		id: 'fb2',
		displayName: 'FB2',
		extensions: ['fb2.zip', 'fb2'],
		uploadExtensions: ['fb2.zip', 'fb2'],
		mimeType: 'application/x-fictionbook+xml',
		uploadAcceptMimes: [
			'application/x-fictionbook+xml',
			'application/xml',
			'text/xml',
			'application/zip',
		],
		capabilities: {
			defaultReader: 'REFLOWABLE',
			supportsNativeViewer: false,
			progressModel: 'LOCATOR',
			thumbnail: 'COVER_ONLY',
			supportsPageAnalysis: false,
			supportsReadium: true,
			supportsSearch: true,
			supportsOpdsPse: false,
			supportsKoboSync: false,
		},
	},
	{
		id: 'pdf',
		displayName: 'PDF',
		extensions: ['pdf'],
		uploadExtensions: ['pdf'],
		mimeType: 'application/pdf',
		uploadAcceptMimes: ['application/pdf'],
		capabilities: {
			defaultReader: 'IMAGE_PAGED',
			supportsNativeViewer: true,
			progressModel: 'PAGED',
			thumbnail: 'ANY_PAGE',
			supportsPageAnalysis: true,
			supportsReadium: false,
			supportsSearch: false,
			supportsOpdsPse: true,
			supportsKoboSync: false,
		},
	},
	{
		id: 'rar',
		displayName: 'CBR / RAR',
		extensions: ['cbr', 'rar'],
		uploadExtensions: ['cbr'],
		mimeType: 'application/vnd.comicbook-rar',
		uploadAcceptMimes: ['application/vnd.rar', 'application/vnd.comicbook-rar'],
		capabilities: {
			defaultReader: 'IMAGE_PAGED',
			supportsNativeViewer: false,
			progressModel: 'PAGED',
			thumbnail: 'ANY_PAGE',
			supportsPageAnalysis: true,
			supportsReadium: false,
			supportsSearch: false,
			supportsOpdsPse: true,
			supportsKoboSync: false,
		},
	},
	{
		id: 'zip',
		displayName: 'CBZ / ZIP',
		extensions: ['cbz', 'zip'],
		uploadExtensions: ['cbz'],
		mimeType: 'application/vnd.comicbook+zip',
		uploadAcceptMimes: ['application/zip', 'application/vnd.comicbook+zip'],
		capabilities: {
			defaultReader: 'IMAGE_PAGED',
			supportsNativeViewer: false,
			progressModel: 'PAGED',
			thumbnail: 'ANY_PAGE',
			supportsPageAnalysis: true,
			supportsReadium: false,
			supportsSearch: false,
			supportsOpdsPse: true,
			supportsKoboSync: false,
		},
	},
]

export function normalizeExtension(extension?: string | null): string {
	return (extension ?? '').trim().replace(/^\.+/, '').toLowerCase()
}

export function findFormatByExtension(
	extension?: string | null,
	formats: readonly SupportedFormatInfo[] = DEFAULT_SUPPORTED_FORMATS,
): SupportedFormatInfo | undefined {
	const normalized = normalizeExtension(extension)
	if (!normalized) return undefined

	return formats.find((format) =>
		format.extensions.some((ext) => normalizeExtension(ext) === normalized),
	)
}

export function findFormatByFileName(
	fileName: string,
	formats: readonly SupportedFormatInfo[] = DEFAULT_SUPPORTED_FORMATS,
): SupportedFormatInfo | undefined {
	if (!fileName || fileName.endsWith('/') || fileName.endsWith('\\')) {
		return undefined
	}

	const basename = fileName.split(/[\\/]/).pop() ?? ''
	if (!basename || basename.startsWith('.')) return undefined

	const lower = basename.toLowerCase()

	let bestMatch: { extLength: number; format: SupportedFormatInfo } | undefined
	for (const format of formats) {
		for (const rawExt of format.extensions) {
			const ext = normalizeExtension(rawExt)
			if (!ext) continue
			const suffix = `.${ext}`
			if (lower.endsWith(suffix) && lower.length > suffix.length) {
				if (!bestMatch || ext.length > bestMatch.extLength) {
					bestMatch = { extLength: ext.length, format }
				}
			}
		}
	}

	return bestMatch?.format
}

export function resolveFormatCapabilities(
	extension?: string | null,
	explicit?: Partial<FormatCapabilitiesLike> | null,
	formats: readonly SupportedFormatInfo[] = DEFAULT_SUPPORTED_FORMATS,
): FormatCapabilitiesLike {
	const base =
		findFormatByExtension(extension, formats)?.capabilities ?? UNKNOWN_FORMAT_CAPABILITIES
	if (!explicit) {
		return base
	}

	return {
		defaultReader:
			explicit.defaultReader !== undefined ? explicit.defaultReader : base.defaultReader,
		supportsNativeViewer: explicit.supportsNativeViewer ?? base.supportsNativeViewer,
		progressModel: explicit.progressModel ?? base.progressModel,
		thumbnail: explicit.thumbnail ?? base.thumbnail,
		supportsPageAnalysis: explicit.supportsPageAnalysis ?? base.supportsPageAnalysis,
		supportsReadium: explicit.supportsReadium ?? base.supportsReadium,
		supportsSearch: explicit.supportsSearch ?? base.supportsSearch,
		supportsOpdsPse: explicit.supportsOpdsPse ?? base.supportsOpdsPse,
		supportsKoboSync: explicit.supportsKoboSync ?? base.supportsKoboSync,
	}
}

export function getSupportedExtensions(
	formats: readonly SupportedFormatInfo[] = DEFAULT_SUPPORTED_FORMATS,
): string[] {
	const seen = new Set<string>()
	for (const format of formats) {
		for (const ext of format.extensions) {
			const normalized = normalizeExtension(ext)
			if (normalized) {
				seen.add(normalized)
			}
		}
	}
	return Array.from(seen).sort()
}

export function buildUploadAcceptMap(
	formats: readonly SupportedFormatInfo[] = DEFAULT_SUPPORTED_FORMATS,
	mode: 'books' | 'series' = 'books',
): Record<string, string[]> {
	if (mode === 'series') {
		return { 'application/zip': ['.zip'] }
	}

	const accept: Record<string, string[]> = {}
	for (const format of formats) {
		const rawUploadExts =
			format.uploadExtensions ??
			format.extensions.filter(
				(ext) => !DISALLOWED_BOOK_UPLOAD_EXTENSIONS.has(normalizeExtension(ext)),
			)
		const dottedExts = rawUploadExts
			.map((ext) => normalizeExtension(ext))
			.filter(Boolean)
			.map((ext) => `.${ext}`)
		if (!dottedExts.length) continue

		const mimes = new Set([...format.uploadAcceptMimes, format.mimeType])
		for (const mime of mimes) {
			if (!mime) continue
			const existing = accept[mime] ?? []
			accept[mime] = Array.from(new Set([...existing, ...dottedExts]))
		}
	}
	return accept
}
