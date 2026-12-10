import { render, screen } from '@testing-library/react'

import { EpubReaderControls, useEpubReaderContext } from '../context'
import EpubReaderFooter from '../EpubReaderFooter'

vi.mock('@stump/i18n', () => ({
	...vi.importActual('@stump/i18n'),
	useCreateTranslate: () => ({ t: (s: string) => s, translate: (s: string) => s }),
}))

vi.mock('../context', () => ({
	...vi.importActual('../context'),
	useEpubReaderContext: vi.fn(),
}))

vi.mock('../controls', () => ({
	ControlsContainer: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
}))

const mockedUseEpubReaderContext = vi.mocked(useEpubReaderContext)

describe('EpubReaderFooter', () => {
	beforeEach(() => vi.clearAllMocks())

	it('shows 100% and final position when progress reaches completion even if locator totalProgression is 0.99', () => {
		mockedUseEpubReaderContext.mockReturnValue({
			controls: {} as EpubReaderControls,
			readerMeta: {
				bookEntity: {} as never,
				bookMeta: {
					annotations: [],
					bookmarks: {},
					chapter: {
						name: 'Epilogue',
						totalProgression: 0.99,
						locatorPosition: 99,
						totalPositions: 100,
					},
					toc: [],
				},
				progress: 1,
			},
		})

		const { container } = render(<EpubReaderFooter />)

		expect(screen.getByText('Epilogue')).toBeInTheDocument()
		expect(screen.getByText('100 / 100')).toBeInTheDocument()
		expect(container.querySelector('[style*="width: 100%"]')).not.toBeNull()
	})

	it('falls back to percentage label showing 100% when totalPositions is unavailable', () => {
		mockedUseEpubReaderContext.mockReturnValue({
			controls: {} as EpubReaderControls,
			readerMeta: {
				bookEntity: {} as never,
				bookMeta: {
					annotations: [],
					bookmarks: {},
					chapter: {
						name: 'Final Chapter',
						totalProgression: 0.985,
					},
					toc: [],
				},
				progress: 1,
			},
		})

		render(<EpubReaderFooter />)

		expect(screen.getByText('100%')).toBeInTheDocument()
	})

	it('displays in-progress position and percentage normally before the end of the book', () => {
		mockedUseEpubReaderContext.mockReturnValue({
			controls: {} as EpubReaderControls,
			readerMeta: {
				bookEntity: {} as never,
				bookMeta: {
					annotations: [],
					bookmarks: {},
					chapter: {
						name: 'Chapter 4',
						totalProgression: 0.42,
						locatorPosition: 42,
						totalPositions: 100,
					},
					toc: [],
				},
				progress: 0.42,
			},
		})

		const { container } = render(<EpubReaderFooter />)

		expect(screen.getByText('42 / 100')).toBeInTheDocument()
		expect(container.querySelector('[style*="width: 42%"]')).not.toBeNull()
	})
})
