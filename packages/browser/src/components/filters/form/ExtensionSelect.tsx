import { getSupportedExtensions, useSupportedFormats } from '@stump/client'
import { Label, NativeSelect } from '@stump/components'
import { useMemo } from 'react'
import { useFormContext } from 'react-hook-form'

import { useTranslate } from '@/hooks/useTranslate'

import { MediaFilterFormSchema } from './MediaFilterForm'

export default function ExtensionSelect() {
	const { t } = useTranslate()
	const form = useFormContext<MediaFilterFormSchema>()
	const { formats } = useSupportedFormats()

	const extensionOptions = useMemo(
		() =>
			getSupportedExtensions(formats).map((ext) => ({
				label: ext.toUpperCase(),
				value: ext,
			})),
		[formats],
	)

	return (
		<div className="py-1.5">
			<Label htmlFor="extension" className="mb-1.5">
				{t('mediaFilterForm.extensionSelect.label')}
			</Label>
			<NativeSelect
				options={[
					{ label: t('mediaFilterForm.extensionSelect.any'), value: '' },
					...extensionOptions,
				]}
				{...form.register('extension')}
			/>
		</div>
	)
}
