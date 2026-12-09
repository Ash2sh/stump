import {
	findFormatByFileName,
	queryClient,
	type SupportedFormatInfo,
	useGraphQL,
	useSupportedFormats,
} from '@stump/client'
import { cn } from '@stump/components'
import { graphql, MediaAtPathQuery } from '@stump/graphql'
import { Api } from '@stump/sdk'
import { useState } from 'react'

import { usePreferences } from '@/hooks/usePreferences'
import { useTheme } from '@/hooks/useTheme'
import { publicUrl } from '@/utils/publicUrl'

import { EntityImage } from '../entity'

type Props = {
	path: string
	isDirectory: boolean
	thumbSize?: number
	containerClassName?: string
}

function getIconSrc(
	path: string,
	isDirectory: boolean,
	isDark: boolean,
	formats: readonly SupportedFormatInfo[],
): string {
	if (isDirectory) {
		return isDark ? '/assets/icons/Folder.png' : '/assets/icons/Folder_Light.png'
	}

	const format = findFormatByFileName(path, formats)

	if (format?.id === 'pdf') {
		return isDark ? '/assets/icons/Document_pdf.png' : '/assets/icons/Document_pdf_Light.png'
	} else if (format) {
		return isDark ? '/assets/icons/Archive.png' : '/assets/icons/Archive_Light.png'
	} else {
		return isDark ? '/assets/icons/Document.png' : '/assets/icons/Document_Light.png'
	}
}

export default function FileThumbnail({ path, isDirectory, thumbSize, containerClassName }: Props) {
	const {
		preferences: { thumbnailRatio },
	} = usePreferences()
	const { isDarkVariant } = useTheme()
	const { formats } = useSupportedFormats()

	const [failedThumbnailUrl, setFailedThumbnailUrl] = useState<string>()
	const { data } = useGraphQL(
		query,
		['getMediaByPath', path],
		{ path },
		{ enabled: !isDirectory, staleTime: 1000 * 60 * 15 },
	)
	const book = data?.mediaByPath
	const showFallback = !!book && failedThumbnailUrl === book.thumbnail.url

	const iconSrc = publicUrl(getIconSrc(path, isDirectory, isDarkVariant, formats))

	if (thumbSize != undefined) {
		if (isDirectory || showFallback || !book) {
			return (
				<div
					className={cn('relative flex shrink-0 items-center justify-center', containerClassName)}
					style={{ width: thumbSize, height: thumbSize, minWidth: thumbSize, minHeight: thumbSize }}
					onClick={showFallback ? () => setFailedThumbnailUrl(undefined) : undefined}
				>
					<img
						src={iconSrc}
						style={{ width: thumbSize, height: thumbSize }}
						className="object-contain"
						alt=""
					/>
				</div>
			)
		}
		return (
			<div
				className={cn('relative flex shrink-0 items-center justify-center', containerClassName)}
				style={{ width: thumbSize, height: thumbSize, minWidth: thumbSize, minHeight: thumbSize }}
			>
				<EntityImage
					className="max-h-full max-w-full rounded-sm object-contain"
					src={book.thumbnail.url}
					onError={() => setFailedThumbnailUrl(book.thumbnail.url)}
				/>
			</div>
		)
	}

	if (isDirectory || showFallback || !book) {
		return (
			<div
				className={cn('flex items-center justify-center', containerClassName)}
				style={{ aspectRatio: thumbnailRatio }}
			>
				<img src={iconSrc} className="h-full w-full object-contain" alt="" />
			</div>
		)
	}
	return (
		<EntityImage
			className={cn('h-full w-auto rounded-sm object-cover', containerClassName)}
			style={{ aspectRatio: thumbnailRatio }}
			src={book.thumbnail.url}
			onError={() => setFailedThumbnailUrl(book.thumbnail.url)}
		/>
	)
}

const query = graphql(`
	query MediaAtPath($path: String!) {
		mediaByPath(path: $path) {
			id
			resolvedName
			thumbnail {
				url
			}
		}
	}
`)

export type MediaAtPath = MediaAtPathQuery['mediaByPath']

export const getBook = async (path: string, sdk: Api) => {
	try {
		const response = await queryClient.fetchQuery({
			queryKey: ['getMediaByPath', path],
			queryFn: () => sdk.execute(query, { path }),
			staleTime: 1000 * 60 * 15,
		})
		return response.mediaByPath ?? null
	} catch (error) {
		console.error(error)
		return null
	}
}
