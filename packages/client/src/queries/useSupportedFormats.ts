import { graphql } from '@stump/graphql'
import { QueryClient, QueryClientContext, useQuery } from '@tanstack/react-query'
import { useContext } from 'react'

import { useSDKSafe } from '../sdk/context'
import { DEFAULT_SUPPORTED_FORMATS, SupportedFormatInfo } from '../utils/formatCapabilities'

const supportedFormatsQuery = graphql(`
	query SupportedFormats {
		supportedFormats {
			id
			displayName
			extensions
			mimeType
			uploadAcceptMimes
			capabilities {
				defaultReader
				supportsNativeViewer
				progressModel
				thumbnail
				supportsPageAnalysis
				supportsReadium
				supportsSearch
				supportsOpdsPse
				supportsKoboSync
			}
		}
	}
`)

const fallbackQueryClient = new QueryClient()

export function useSupportedFormats(): {
	formats: SupportedFormatInfo[]
	isLoading: boolean
} {
	const existingQueryClient = useContext(QueryClientContext)
	const sdkContext = useSDKSafe()
	const hasProviders = Boolean(existingQueryClient && sdkContext?.sdk)

	const { data, isLoading } = useQuery<SupportedFormatInfo[]>(
		{
			enabled: hasProviders,
			gcTime: Infinity,
			queryFn: async () => {
				if (!sdkContext?.sdk) {
					return DEFAULT_SUPPORTED_FORMATS
				}
				const result = await sdkContext.sdk.execute(supportedFormatsQuery)
				return result.supportedFormats.map((format) => ({
					...format,
					capabilities: {
						...format.capabilities,
						defaultReader: format.capabilities.defaultReader ?? null,
					},
				}))
			},
			queryKey: ['supportedFormats'],
			staleTime: Infinity,
		},
		existingQueryClient ?? fallbackQueryClient,
	)

	return {
		formats: data ?? DEFAULT_SUPPORTED_FORMATS,
		isLoading: hasProviders && isLoading,
	}
}
