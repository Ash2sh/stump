import { resolveFormatCapabilities, UNKNOWN_FORMAT_CAPABILITIES } from '@stump/client'

import { resolveReader } from '../registry'

describe('reader registry', () => {
	it('resolves EPUB and FB2 capabilities to the Readium reader', () => {
		for (const ext of ['epub', 'fb2', 'fb2.zip']) {
			const registration = resolveReader(resolveFormatCapabilities(ext))
			expect(registration?.id).toBe('readium')
			expect(registration?.engine).toBe('REFLOWABLE')
		}
	})

	it('resolves CBZ, CBR, ZIP, and RAR capabilities to the image-paged reader', () => {
		for (const ext of ['cbz', 'cbr', 'zip', 'rar']) {
			const registration = resolveReader(resolveFormatCapabilities(ext))
			expect(registration?.id).toBe('image-paged')
			expect(registration?.engine).toBe('IMAGE_PAGED')
		}
	})

	it('switches PDF between image-paged stream and native document viewer based on preferNative', () => {
		const pdfCaps = resolveFormatCapabilities('pdf')
		expect(resolveReader(pdfCaps, { preferNative: false })?.id).toBe('image-paged')
		expect(resolveReader(pdfCaps, { preferNative: true })?.id).toBe('native-pdf')
	})

	it('ignores preferNative when the format does not support a native viewer', () => {
		const cbzCaps = resolveFormatCapabilities('cbz')
		expect(resolveReader(cbzCaps, { preferNative: true })?.id).toBe('image-paged')
	})

	it('returns undefined for unknown capabilities or explicit null defaultReader so the unsupported fallback renders', () => {
		expect(resolveReader(UNKNOWN_FORMAT_CAPABILITIES)).toBeUndefined()
		expect(resolveReader(resolveFormatCapabilities('bin'))).toBeUndefined()
		expect(
			resolveReader(resolveFormatCapabilities('epub', { defaultReader: null })),
		).toBeUndefined()
		expect(resolveReader(resolveFormatCapabilities('pdf', { defaultReader: null }))).toBeUndefined()
	})
})
