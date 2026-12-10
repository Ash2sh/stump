import {
	buildUploadAcceptMap,
	DEFAULT_SUPPORTED_FORMATS,
	findFormatByExtension,
	findFormatByFileName,
	getSupportedExtensions,
	normalizeExtension,
	resolveFormatCapabilities,
	SupportedFormatInfo,
	UNKNOWN_FORMAT_CAPABILITIES,
} from '../formatCapabilities'

describe('formatCapabilities', () => {
	it('normalizes extensions by trimming whitespace, leading dots, and case', () => {
		expect(normalizeExtension('.EPUB')).toBe('epub')
		expect(normalizeExtension('  ..CBZ ')).toBe('cbz')
		expect(normalizeExtension(null)).toBe('')
	})

	it('resolves formats by extension and file name including compound suffixes', () => {
		expect(findFormatByExtension('PDF')?.id).toBe('pdf')
		expect(findFormatByExtension('.cbz')?.id).toBe('zip')
		expect(findFormatByExtension('fb2')?.id).toBe('fb2')
		expect(findFormatByExtension('.FB2.ZIP')?.id).toBe('fb2')
		expect(findFormatByExtension('unknown')).toBeUndefined()

		expect(findFormatByFileName('book.fb2')?.id).toBe('fb2')
		expect(findFormatByFileName('book.fb2.zip')?.id).toBe('fb2')
		expect(findFormatByFileName('nested/dir/BOOK.FB2.ZIP')?.id).toBe('fb2')
		expect(findFormatByFileName('.fb2')).toBeUndefined()
		expect(findFormatByFileName('.fb2.zip')).toBeUndefined()
		expect(findFormatByFileName('subdir/.fb2.zip')).toBeUndefined()

		const customFormats: SupportedFormatInfo[] = [
			...DEFAULT_SUPPORTED_FORMATS,
			{
				id: 'custom-archive',
				displayName: 'Custom Archive (ZIP)',
				extensions: ['custom.zip', 'custom'],
				mimeType: 'application/x-custom-archive',
				uploadAcceptMimes: ['application/zip', 'application/x-custom-archive'],
				capabilities: {
					...UNKNOWN_FORMAT_CAPABILITIES,
					defaultReader: 'REFLOWABLE',
					progressModel: 'LOCATOR',
					supportsReadium: true,
				},
			},
		]
		expect(findFormatByFileName('book.custom.zip', customFormats)?.id).toBe('custom-archive')
		expect(findFormatByFileName('nested/dir/book.custom.zip', customFormats)?.id).toBe(
			'custom-archive',
		)
		expect(findFormatByFileName('nested\\dir\\book.epub', customFormats)?.id).toBe('epub')
		expect(findFormatByFileName('.epub', customFormats)).toBeUndefined()
		expect(findFormatByFileName('subdir/.epub', customFormats)).toBeUndefined()
		expect(findFormatByFileName('subdir\\.epub', customFormats)).toBeUndefined()
		expect(findFormatByFileName('dir.epub/', customFormats)).toBeUndefined()
		expect(findFormatByFileName('dir.epub\\', customFormats)).toBeUndefined()
		expect(findFormatByFileName('book.epub ', customFormats)).toBeUndefined()
	})

	it('resolves explicit overrides including null defaultReader and falls back safely for unknown formats', () => {
		expect(resolveFormatCapabilities('epub')).toEqual(DEFAULT_SUPPORTED_FORMATS[0]?.capabilities)

		expect(
			resolveFormatCapabilities('txt', {
				defaultReader: 'REFLOWABLE',
				progressModel: 'LOCATOR',
			}),
		).toEqual({
			...UNKNOWN_FORMAT_CAPABILITIES,
			defaultReader: 'REFLOWABLE',
			progressModel: 'LOCATOR',
		})

		expect(
			resolveFormatCapabilities('epub', {
				defaultReader: null,
			}),
		).toEqual({
			...DEFAULT_SUPPORTED_FORMATS[0]?.capabilities,
			defaultReader: null,
		})

		expect(UNKNOWN_FORMAT_CAPABILITIES.defaultReader).toBeNull()
		expect(resolveFormatCapabilities('bin')).toEqual(UNKNOWN_FORMAT_CAPABILITIES)
	})

	it('builds sorted supported extension lists and upload accept maps without raw zip/rar for books', () => {
		expect(getSupportedExtensions()).toEqual([
			'cbr',
			'cbz',
			'epub',
			'fb2',
			'fb2.zip',
			'pdf',
			'rar',
			'zip',
		])

		expect(buildUploadAcceptMap(DEFAULT_SUPPORTED_FORMATS, 'series')).toEqual({
			'application/zip': ['.zip'],
		})

		const booksAccept = buildUploadAcceptMap(DEFAULT_SUPPORTED_FORMATS, 'books')
		expect(booksAccept['application/epub+zip']).toEqual(['.epub'])
		expect(booksAccept['application/x-fictionbook+xml']).toEqual(['.fb2.zip', '.fb2'])
		expect(booksAccept['application/xml']).toEqual(['.fb2.zip', '.fb2'])
		expect(booksAccept['text/xml']).toEqual(['.fb2.zip', '.fb2'])
		expect(booksAccept['application/pdf']).toEqual(['.pdf'])
		expect(booksAccept['application/vnd.comicbook+zip']).toEqual(['.cbz'])
		expect(booksAccept['application/vnd.rar']).toEqual(['.cbr'])
		expect(booksAccept['application/zip']).toEqual(['.epub', '.fb2.zip', '.fb2', '.cbz'])

		// Also verify GraphQL-like formats without explicit uploadExtensions exclude raw zip/rar
		const graphqlLikeFormats: SupportedFormatInfo[] = DEFAULT_SUPPORTED_FORMATS.map((format) => ({
			...format,
			uploadExtensions: undefined,
		}))
		const graphqlBooksAccept = buildUploadAcceptMap(graphqlLikeFormats, 'books')
		expect(graphqlBooksAccept['application/x-fictionbook+xml']).toEqual(['.fb2.zip', '.fb2'])
		expect(graphqlBooksAccept['application/vnd.comicbook+zip']).toEqual(['.cbz'])
		expect(graphqlBooksAccept['application/vnd.rar']).toEqual(['.cbr'])
		expect(graphqlBooksAccept['application/zip']).toEqual(['.epub', '.fb2.zip', '.fb2', '.cbz'])
	})
})
