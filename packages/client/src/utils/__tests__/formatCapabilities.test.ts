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
		expect(findFormatByExtension('unknown')).toBeUndefined()

		const customFormats: SupportedFormatInfo[] = [
			...DEFAULT_SUPPORTED_FORMATS,
			{
				id: 'fb2-zip',
				displayName: 'FB2 (ZIP)',
				extensions: ['fb2.zip', 'fb2'],
				mimeType: 'application/x-fictionbook+xml',
				uploadAcceptMimes: ['application/zip', 'text/xml'],
				capabilities: {
					...UNKNOWN_FORMAT_CAPABILITIES,
					defaultReader: 'REFLOWABLE',
					progressModel: 'LOCATOR',
					supportsReadium: true,
				},
			},
		]
		expect(findFormatByFileName('novel.fb2.zip', customFormats)?.id).toBe('fb2-zip')
		expect(findFormatByFileName('.epub', customFormats)).toBeUndefined()
	})

	it('resolves explicit overrides and falls back safely for unknown formats', () => {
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

		expect(resolveFormatCapabilities('bin')).toEqual(UNKNOWN_FORMAT_CAPABILITIES)
	})

	it('builds sorted supported extension lists and upload accept maps', () => {
		expect(getSupportedExtensions()).toEqual(['cbr', 'cbz', 'epub', 'pdf', 'rar', 'zip'])

		expect(buildUploadAcceptMap(DEFAULT_SUPPORTED_FORMATS, 'series')).toEqual({
			'application/zip': ['.zip'],
		})

		const booksAccept = buildUploadAcceptMap(DEFAULT_SUPPORTED_FORMATS, 'books')
		expect(booksAccept['application/epub+zip']).toEqual(['.epub'])
		expect(booksAccept['application/pdf']).toEqual(['.pdf'])
		expect(booksAccept['application/vnd.comicbook+zip']).toEqual(['.cbz', '.zip'])
		expect(booksAccept['application/vnd.rar']).toEqual(['.cbr', '.rar'])
		expect(booksAccept['application/zip']).toEqual(['.epub', '.cbz', '.zip'])
	})
})
