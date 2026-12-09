import {
	type FormatCapabilitiesLike,
	parseGraphQLPercentageDecimal,
	resolveFormatCapabilities,
} from '@stump/client'

export type ReadProgressLike =
	| {
			page?: number | null
			percentageCompleted?: number | string | null
			locator?: { href?: string | null } | null
	  }
	| null
	| undefined

export function isEbookExtension(
	extension: string,
	capabilities?: Partial<FormatCapabilitiesLike> | null,
): boolean {
	return resolveFormatCapabilities(extension, capabilities).progressModel === 'LOCATOR'
}

/**
 * Whether read progress should be treated as locator/ebook percentage rather than paged.
 */
export function isEbookReadProgress(
	readProgress: ReadProgressLike,
	extension?: string | null,
	capabilities?: Partial<FormatCapabilitiesLike> | null,
): boolean {
	if (!readProgress) return false
	if (readProgress.locator?.href) return true
	if (capabilities?.progressModel === 'LOCATOR') return true
	if (extension && isEbookExtension(extension, capabilities)) return true
	return false
}

/**
 * Progress percent for library cards and continue-reading surfaces.
 * Prefers locator percentage when available; falls back to page-based progress.
 */
export function readProgressPercent(
	readProgress: ReadProgressLike,
	pages: number,
	extension?: string | null,
	capabilities?: Partial<FormatCapabilitiesLike> | null,
): number | null {
	if (!readProgress) return null

	const { percentageCompleted, page } = readProgress
	const isEbook = isEbookReadProgress(readProgress, extension, capabilities)

	const percentage = parseGraphQLPercentageDecimal(percentageCompleted)
	if (isEbook && percentage != null) {
		return Math.round(percentage)
	}

	if (page && page > 0 && pages > 0) {
		const percent = Math.round((page / pages) * 100)
		return Math.min(Math.max(percent, 0), 100)
	}

	return null
}
