import { isEbookExtension, isEbookReadProgress, readProgressPercent } from '../readingProgress'

describe('readingProgress', () => {
	it('detects locator progress models from extension fallback or explicit capabilities', () => {
		expect(isEbookExtension('epub')).toBe(true)
		expect(isEbookExtension('fb2')).toBe(true)
		expect(isEbookExtension('fb2.zip')).toBe(true)
		expect(isEbookExtension('cbz')).toBe(false)
		expect(isEbookExtension('txt', { progressModel: 'LOCATOR' })).toBe(true)
		expect(isEbookExtension('epub', { progressModel: 'PAGED' })).toBe(false)
	})

	it('treats locator-only progress as ebook', () => {
		expect(
			isEbookReadProgress({
				locator: { href: 'chapter1.xhtml' },
				percentageCompleted: 0.42,
			}),
		).toBe(true)

		expect(
			isEbookReadProgress({ percentageCompleted: 0.5 }, 'custom', { progressModel: 'LOCATOR' }),
		).toBe(true)
	})

	it('uses percentage for locator-only Readium sessions', () => {
		expect(
			readProgressPercent(
				{
					locator: { href: 'chapter1.xhtml' },
					percentageCompleted: 0.42,
				},
				0,
				'epub',
			),
		).toBe(42)
	})

	it('falls back to page-based progress for comics', () => {
		expect(readProgressPercent({ page: 25 }, 100, 'cbz')).toBe(25)
	})
})
