<script lang="ts">
	import { isTauri } from '@tauri-apps/api/core';
	import { listen, type UnlistenFn } from '@tauri-apps/api/event';
	import { onDestroy, untrack } from 'svelte';
	import {
		Bookmark,
		Camera,
		Check,
		Code2,
		Copy,
		Download,
		ExternalLink,
		FileCode2,
		FolderSync,
		Highlighter,
		Mic,
		NotebookPen,
		Paperclip,
		RefreshCw,
		Save,
		ShieldAlert,
		SlidersHorizontal,
		Subtitles,
		TriangleAlert,
		Upload,
		X
	} from 'lucide-svelte';
	import {
		OBSIDIAN_NOTE_UPDATED_EVENT,
		captureFrameCodeOcr,
		configureObsidianVault,
		exportFlashcardsAnki,
		getDualSubtitles,
		getObsidianStatus,
		listLectureNotes,
		realignLectureNotes,
		runOfflineWhisper,
		saveAnchoredNote,
		shiftSubtitleWaveformSync
	} from '../../ipc';
	import { overlayStore } from '../../state/overlay.svelte';
	import { playerStore } from '../../state/player.svelte';
	import {
		DRM_BLACK_FRAME_DETECTED_CODE,
		formatAppError,
		isAppErrorPayload,
		type ActiveSubtitlesSnapshot,
		type AnkiExportReportDto,
		type DualSubtitlesDto,
		type LectureAttachmentItem,
		type NoteDto,
		type NoteType,
		type ObsidianNoteUpdatedEvent,
		type ObsidianVaultStatusDto,
		type OcrResultDto,
		type SubtitleCueDto,
		type WhisperModelSize,
		type WhisperProgress
	} from '../../types';

	type WorkspaceTab = 'notes' | 'ocr' | 'transcript' | 'attachments';

	interface WorkspacePaneProps {
		onActiveSubtitlesChange?: (snapshot: ActiveSubtitlesSnapshot) => void;
	}

	const INTERACTIVE_TAGS = new Set(['INPUT', 'TEXTAREA', 'SELECT', 'BUTTON', 'A']);

	const NOTE_TYPE_LABELS: Record<NoteType, string> = {
		note: 'Note',
		highlight: 'Highlight',
		ocr_code: 'Code OCR'
	};

	const NOTE_TYPE_BADGE_CLASSES: Record<NoteType, string> = {
		note: 'border-white/12 bg-white/[0.06] text-[var(--text-primary)]',
		highlight:
			'border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] text-[var(--status-warning)]',
		ocr_code:
			'border-[var(--accent-primary)]/40 bg-[var(--accent-subtle)] text-[var(--accent-primary)]'
	};

	const WHISPER_MODEL_OPTIONS: ReadonlyArray<{ value: WhisperModelSize; label: string }> = [
		{ value: 'tiny', label: 'Tiny (ggml-tiny.bin)' },
		{ value: 'base', label: 'Base (ggml-base.bin)' },
		{ value: 'small', label: 'Small (ggml-small.bin)' },
		{ value: 'medium', label: 'Medium (ggml-medium.bin)' }
	];

	let { onActiveSubtitlesChange }: WorkspacePaneProps = $props();

	let activeTab = $state<WorkspaceTab>('notes');

	let notes = $state<NoteDto[]>([]);
	let loadingNotes = $state(false);
	let noteEditorId = $state<string | null>(null);
	let noteDraftType = $state<NoteType>('note');
	let noteDraftBody = $state('');
	let noteDraftAnchor = $state<string | null>(null);
	let noteDraftTimestampSec = $state<number | null>(null);
	let savingNote = $state(false);
	let realigningNotes = $state(false);
	let notesStatusMessage = $state<string | null>(null);
	let notesErrorMessage = $state<string | null>(null);

	let obsidianStatus = $state<ObsidianVaultStatusDto | null>(null);
	let vaultPathInput = $state('');
	let configuringVault = $state(false);

	let exportingAnki = $state(false);
	let ankiReport = $state<AnkiExportReportDto | null>(null);

	let ocrBusy = $state(false);
	let ocrResult = $state<OcrResultDto | null>(null);
	let ocrDrmWarning = $state<string | null>(null);
	let ocrError = $state<string | null>(null);
	let ocrDragActive = $state(false);
	let ocrCopied = $state(false);
	let ocrCopiedTimer: ReturnType<typeof setTimeout> | null = null;

	let subtitles = $state<DualSubtitlesDto | null>(null);
	let primaryLang = $state('en');
	let secondaryLang = $state('');
	let loadingSubtitles = $state(false);
	let subtitleError = $state<string | null>(null);
	let syncStatusMessage = $state<string | null>(null);
	let syncingSubtitles = $state(false);
	let showWaveformSync = $state(false);
	let syncFirstOriginalSec = $state('0');
	let syncFirstTargetSec = $state('0');
	let syncSecondOriginalSec = $state('60');
	let syncSecondTargetSec = $state('60');

	let whisperModelSize = $state<WhisperModelSize>('base');
	let whisperBusy = $state(false);
	let whisperProgress = $state<WhisperProgress | null>(null);
	let whisperError = $state<string | null>(null);

	const mounted = $derived(playerStore.mounted);
	const canRunWhisper = $derived(
		Boolean(mounted && !mounted.is_drm_protected && mounted.local_video_path)
	);
	const currentTimeSec = $derived(playerStore.currentTimeSec);
	const currentTimeMs = $derived(Math.floor(Math.max(0, currentTimeSec) * 1000));

	const primaryCues = $derived(subtitles?.primary_cues ?? []);
	const secondaryCues = $derived(subtitles?.secondary_cues ?? []);
	const availableLangs = $derived(subtitles?.available_langs ?? []);

	const activePrimaryCue = $derived(findActiveCue(primaryCues, currentTimeMs));
	const activeSecondaryCue = $derived(findActiveCue(secondaryCues, currentTimeMs));

	const parsedAttachments = $derived(parseAttachmentsJson(mounted?.attachments_json ?? '[]'));

	function isInteractiveOrEditorTarget(target: EventTarget | null): boolean {
		const el =
			target instanceof HTMLElement
				? target
				: document.activeElement instanceof HTMLElement
					? document.activeElement
					: null;
		if (!el) {
			return false;
		}
		if (INTERACTIVE_TAGS.has(el.tagName) || el.isContentEditable) {
			return true;
		}
		return (
			el.closest('.note-editor, .command-palette, [role="dialog"], [contenteditable="true"]') !==
			null
		);
	}

	function formatSeconds(totalSec: number): string {
		const clamped = Math.max(0, Math.floor(totalSec));
		const hours = Math.floor(clamped / 3600);
		const minutes = Math.floor((clamped % 3600) / 60);
		const seconds = clamped % 60;
		const mm = String(minutes).padStart(2, '0');
		const ss = String(seconds).padStart(2, '0');
		return hours > 0 ? `${hours}:${mm}:${ss}` : `${mm}:${ss}`;
	}

	function cueDisplayText(cue: SubtitleCueDto): string {
		const repaired = cue.repaired_text.trim();
		return repaired.length > 0 ? repaired : cue.raw_text.trim();
	}

	function findActiveCue(cues: SubtitleCueDto[], timeMs: number): SubtitleCueDto | null {
		for (const cue of cues) {
			if (
				(cue.start_ms <= timeMs && timeMs < cue.end_ms) ||
				(cue.start_ms === timeMs && cue.end_ms === timeMs)
			) {
				return cue;
			}
		}
		return null;
	}

	function findSecondaryCueForTimestamp(cues: SubtitleCueDto[], startMs: number): string | null {
		const match = findActiveCue(cues, startMs);
		return match ? cueDisplayText(match) : null;
	}

	function isRecord(value: unknown): value is Record<string, unknown> {
		return typeof value === 'object' && value !== null && !Array.isArray(value);
	}

	function readStringField(obj: Record<string, unknown>, key: string): string | null {
		const value = obj[key];
		if (typeof value === 'string') {
			const trimmed = value.trim();
			return trimmed.length > 0 ? trimmed : null;
		}
		return null;
	}

	function extractAttachmentUrl(obj: Record<string, unknown>): string | null {
		const direct =
			readStringField(obj, 'external_url') ??
			readStringField(obj, 'url') ??
			readStringField(obj, 'file');
		if (direct) {
			return direct;
		}
		const downloadUrls = obj['download_urls'];
		if (isRecord(downloadUrls)) {
			for (const entry of Object.values(downloadUrls)) {
				if (Array.isArray(entry)) {
					for (const candidate of entry) {
						if (isRecord(candidate)) {
							const nested = readStringField(candidate, 'file') ?? readStringField(candidate, 'url');
							if (nested) {
								return nested;
							}
						}
					}
				}
			}
		}
		return null;
	}

	function parseAttachmentsJson(raw: string): LectureAttachmentItem[] {
		let parsed: unknown;
		try {
			parsed = JSON.parse(raw);
		} catch {
			return [];
		}
		if (!Array.isArray(parsed)) {
			return [];
		}

		const items: LectureAttachmentItem[] = [];
		for (let idx = 0; idx < parsed.length; idx += 1) {
			const entry: unknown = parsed[idx];
			if (!isRecord(entry)) {
				continue;
			}
			const filename = readStringField(entry, 'filename');
			const title =
				readStringField(entry, 'title') ?? filename ?? `Supplementary File ${idx + 1}`;
			const url = extractAttachmentUrl(entry);
			const assetType = readStringField(entry, 'asset_type');
			const rawId = entry['id'];
			const id =
				typeof rawId === 'number' || typeof rawId === 'string'
					? String(rawId)
					: `att-${idx}`;

			items.push({ id, title, filename, url, assetType });
		}
		return items;
	}

	async function refreshObsidianStatus(): Promise<void> {
		if (!isTauri()) {
			return;
		}
		try {
			const status = await getObsidianStatus();
			obsidianStatus = status;
			if (status.vault_path && vaultPathInput.trim().length === 0) {
				vaultPathInput = status.vault_path;
			}
		} catch {
			return;
		}
	}

	async function loadNotesForLecture(lectureId: number): Promise<void> {
		if (!isTauri()) {
			notes = [];
			return;
		}
		loadingNotes = true;
		notesErrorMessage = null;
		try {
			notes = await listLectureNotes(lectureId);
		} catch (err: unknown) {
			notesErrorMessage = formatAppError(err);
		} finally {
			loadingNotes = false;
		}
	}

	async function loadSubtitlesForLecture(
		lectureId: number,
		requestedPrimary: string,
		requestedSecondary: string
	): Promise<void> {
		if (!isTauri()) {
			subtitles = null;
			return;
		}
		loadingSubtitles = true;
		subtitleError = null;
		try {
			let dto = await getDualSubtitles(
				lectureId,
				requestedPrimary,
				requestedSecondary || null
			);
			const fallbackLang = dto.available_langs[0];
			if (
				dto.primary_cues.length === 0 &&
				fallbackLang !== undefined &&
				!dto.available_langs.includes(requestedPrimary)
			) {
				primaryLang = fallbackLang;
				dto = await getDualSubtitles(
					lectureId,
					fallbackLang,
					requestedSecondary && requestedSecondary !== fallbackLang
						? requestedSecondary
						: null
				);
			}
			subtitles = dto;
		} catch (err: unknown) {
			subtitleError = formatAppError(err);
		} finally {
			loadingSubtitles = false;
		}
	}

	function resetDraftEditor(): void {
		noteEditorId = null;
		noteDraftType = 'note';
		noteDraftBody = '';
		noteDraftAnchor = null;
		noteDraftTimestampSec = null;
	}

	function startEditingNote(note: NoteDto): void {
		noteEditorId = note.id;
		noteDraftType = note.note_type;
		noteDraftBody = note.markdown_body;
		noteDraftAnchor = note.transcript_anchor_text;
		noteDraftTimestampSec = note.position_sec;
		notesErrorMessage = null;
		activeTab = 'notes';
	}

	async function handleSaveNote(): Promise<void> {
		if (!mounted) {
			return;
		}
		const trimmedBody = noteDraftBody.trim();
		if (trimmedBody.length === 0) {
			notesErrorMessage = 'Write a note before saving.';
			return;
		}
		if (!isTauri()) {
			notesErrorMessage = 'Notes require the desktop runtime.';
			return;
		}

		savingNote = true;
		notesErrorMessage = null;
		notesStatusMessage = null;
		try {
			const positionSec = noteDraftTimestampSec ?? Math.floor(Math.max(0, currentTimeSec));
			const anchorText =
				noteDraftAnchor ?? (activePrimaryCue ? cueDisplayText(activePrimaryCue) : null);

			await saveAnchoredNote({
				id: noteEditorId,
				lecture_id: mounted.lecture_id,
				position_sec: positionSec,
				transcript_anchor_text: anchorText,
				note_type: noteDraftType,
				markdown_body: trimmedBody
			});
			resetDraftEditor();
			await Promise.all([loadNotesForLecture(mounted.lecture_id), refreshObsidianStatus()]);
			notesStatusMessage = `Saved anchored note at ${formatSeconds(positionSec)}.`;
		} catch (err: unknown) {
			notesErrorMessage = formatAppError(err);
		} finally {
			savingNote = false;
		}
	}

	async function handleQuickShortcutNote(kind: 'bookmark' | 'highlight'): Promise<void> {
		if (!mounted || !isTauri()) {
			return;
		}
		const positionSec = Math.floor(Math.max(0, currentTimeSec));
		const activeCueText = activePrimaryCue ? cueDisplayText(activePrimaryCue) : null;

		const noteType: NoteType = kind === 'highlight' ? 'highlight' : 'note';
		const markdownBody =
			kind === 'highlight'
				? activeCueText
					? `> ${activeCueText}`
					: `Transcript highlight at ${formatSeconds(positionSec)}`
				: `Bookmark at ${formatSeconds(positionSec)}`;

		savingNote = true;
		notesErrorMessage = null;
		notesStatusMessage = null;
		try {
			await saveAnchoredNote({
				lecture_id: mounted.lecture_id,
				position_sec: positionSec,
				transcript_anchor_text: activeCueText,
				note_type: noteType,
				markdown_body: markdownBody
			});
			await Promise.all([loadNotesForLecture(mounted.lecture_id), refreshObsidianStatus()]);
			notesStatusMessage =
				kind === 'highlight'
					? `Highlighted transcript at ${formatSeconds(positionSec)}.`
					: `Bookmarked ${formatSeconds(positionSec)}.`;
		} catch (err: unknown) {
			notesErrorMessage = formatAppError(err);
		} finally {
			savingNote = false;
		}
	}

	async function handleRealignNotes(): Promise<void> {
		if (!mounted || !isTauri()) {
			return;
		}
		realigningNotes = true;
		notesErrorMessage = null;
		notesStatusMessage = null;
		try {
			const report = await realignLectureNotes(mounted.lecture_id);
			await loadNotesForLecture(mounted.lecture_id);
			notesStatusMessage =
				report.realigned.length > 0
					? `Realigned ${report.realigned.length} of ${report.notes_checked} anchored notes.`
					: `Checked ${report.notes_checked} notes; all anchors are already aligned.`;
		} catch (err: unknown) {
			notesErrorMessage = formatAppError(err);
		} finally {
			realigningNotes = false;
		}
	}

	async function handleConfigureObsidianVault(): Promise<void> {
		const trimmed = vaultPathInput.trim();
		if (trimmed.length === 0) {
			notesErrorMessage = 'Enter an existing Obsidian vault folder path.';
			return;
		}
		if (!isTauri()) {
			return;
		}
		configuringVault = true;
		notesErrorMessage = null;
		notesStatusMessage = null;
		try {
			const status = await configureObsidianVault(trimmed);
			obsidianStatus = status;
			notesStatusMessage = `Obsidian vault synced (${status.synced_notes} notes).`;
		} catch (err: unknown) {
			notesErrorMessage = formatAppError(err);
		} finally {
			configuringVault = false;
		}
	}

	async function handleExportAnki(): Promise<void> {
		if (!mounted || !isTauri()) {
			return;
		}
		exportingAnki = true;
		notesErrorMessage = null;
		notesStatusMessage = null;
		try {
			const report = await exportFlashcardsAnki(mounted.course_id);
			ankiReport = report;
			notesStatusMessage = `Exported ${report.cards_exported} flashcards to Anki (.tsv & .apkg).`;
		} catch (err: unknown) {
			notesErrorMessage = formatAppError(err);
		} finally {
			exportingAnki = false;
		}
	}

	async function runCodeOcr(imageBytes: number[] | null): Promise<void> {
		if (!mounted || !isTauri()) {
			return;
		}
		ocrBusy = true;
		ocrDrmWarning = null;
		ocrError = null;
		ocrCopied = false;

		const timestampSec = Math.floor(Math.max(0, currentTimeSec));
		try {
			const result = await captureFrameCodeOcr(mounted.lecture_id, timestampSec, imageBytes);
			ocrResult = result;
			if (result.saved_note_id) {
				await Promise.all([
					loadNotesForLecture(mounted.lecture_id),
					refreshObsidianStatus()
				]);
			}
		} catch (err: unknown) {
			if (isAppErrorPayload(err) && err.code === DRM_BLACK_FRAME_DETECTED_CODE) {
				ocrDrmWarning =
					'DRM black frame detected. Hardware/Widevine protection blocked frame capture for this lecture.';
			} else {
				ocrError = formatAppError(err);
			}
		} finally {
			ocrBusy = false;
		}
	}

	async function handleOcrFile(file: File | null | undefined): Promise<void> {
		if (!file) {
			return;
		}
		const buffer = await file.arrayBuffer();
		const bytes = Array.from(new Uint8Array(buffer));
		await runCodeOcr(bytes);
	}

	function handleOcrFileInputChange(event: Event): void {
		const input = event.currentTarget;
		if (!(input instanceof HTMLInputElement)) {
			return;
		}
		const file = input.files?.[0];
		input.value = '';
		void handleOcrFile(file);
	}

	function handleOcrDrop(event: DragEvent): void {
		event.preventDefault();
		ocrDragActive = false;
		const file = event.dataTransfer?.files?.[0];
		void handleOcrFile(file);
	}

	async function handleCopyOcrText(): Promise<void> {
		const text = ocrResult?.extracted_text;
		if (!text) {
			return;
		}
		try {
			await navigator.clipboard.writeText(text);
			ocrCopied = true;
			if (ocrCopiedTimer !== null) {
				clearTimeout(ocrCopiedTimer);
			}
			ocrCopiedTimer = setTimeout(() => {
				ocrCopied = false;
				ocrCopiedTimer = null;
			}, 1800);
		} catch {
			ocrError = 'Failed to copy OCR code to clipboard.';
		}
	}

	async function handleApplyWaveformSync(): Promise<void> {
		if (!mounted || !isTauri()) {
			return;
		}
		const p1Orig = Number(syncFirstOriginalSec);
		const p1Target = Number(syncFirstTargetSec);
		const p2Orig = Number(syncSecondOriginalSec);
		const p2Target = Number(syncSecondTargetSec);

		if (
			!Number.isFinite(p1Orig) ||
			!Number.isFinite(p1Target) ||
			!Number.isFinite(p2Orig) ||
			!Number.isFinite(p2Target)
		) {
			subtitleError = 'Enter valid numeric timestamps in seconds for both anchor points.';
			return;
		}

		syncingSubtitles = true;
		subtitleError = null;
		syncStatusMessage = null;
		try {
			const res = await shiftSubtitleWaveformSync(mounted.lecture_id, primaryLang, {
				first_original_ms: Math.round(p1Orig * 1000),
				first_target_ms: Math.round(p1Target * 1000),
				second_original_ms: Math.round(p2Orig * 1000),
				second_target_ms: Math.round(p2Target * 1000)
			});
			await loadSubtitlesForLecture(mounted.lecture_id, primaryLang, secondaryLang);
			syncStatusMessage = `Shifted ${res.cues_updated} cues (scale ${res.scale.toFixed(3)}x, offset ${Math.round(res.offset_ms)}ms).`;
		} catch (err: unknown) {
			subtitleError = formatAppError(err);
		} finally {
			syncingSubtitles = false;
		}
	}

	async function handleRunOfflineWhisper(): Promise<void> {
		if (!mounted || !canRunWhisper || whisperBusy || !isTauri()) {
			return;
		}
		const targetLectureId = mounted.lecture_id;
		whisperBusy = true;
		whisperError = null;
		whisperProgress = {
			lecture_id: targetLectureId,
			stage: 'extracting_audio',
			percent: 5,
			cues_indexed: 0,
			message: 'Starting offline Whisper transcription...'
		};

		try {
			const finalProgress = await runOfflineWhisper(
				targetLectureId,
				whisperModelSize,
				(progress) => {
					if (playerStore.mounted?.lecture_id === targetLectureId) {
						whisperProgress = progress;
					}
				}
			);
			if (playerStore.mounted?.lecture_id === targetLectureId) {
				whisperProgress = finalProgress;
				if (primaryCues.length === 0) {
					primaryLang = 'en';
				}
				await loadSubtitlesForLecture(targetLectureId, primaryLang, secondaryLang);
			}
		} catch (err: unknown) {
			if (playerStore.mounted?.lecture_id === targetLectureId) {
				whisperProgress = null;
				whisperError = formatAppError(err);
			}
		} finally {
			whisperBusy = false;
		}
	}

	$effect(() => {
		onActiveSubtitlesChange?.({
			primaryText: activePrimaryCue ? cueDisplayText(activePrimaryCue) : null,
			secondaryText: activeSecondaryCue ? cueDisplayText(activeSecondaryCue) : null,
			primaryLang: subtitles?.primary_lang ?? primaryLang,
			secondaryLang: subtitles?.secondary_lang ?? (secondaryLang || undefined)
		});
	});

	onDestroy(() => {
		if (ocrCopiedTimer !== null) {
			clearTimeout(ocrCopiedTimer);
		}
	});

	$effect(() => {
		const lectureId = mounted?.lecture_id ?? null;
		resetDraftEditor();
		notesStatusMessage = null;
		notesErrorMessage = null;
		ocrResult = null;
		ocrDrmWarning = null;
		ocrError = null;
		ankiReport = null;
		whisperProgress = null;
		whisperError = null;

		if (lectureId === null) {
			notes = [];
			subtitles = null;
			return;
		}

		const { initialPrimary, initialSecondary } = untrack(() => ({
			initialPrimary: primaryLang,
			initialSecondary: secondaryLang
		}));
		void loadNotesForLecture(lectureId);
		void loadSubtitlesForLecture(lectureId, initialPrimary, initialSecondary);
	});

	$effect(() => {
		if (!isTauri()) {
			return;
		}
		void refreshObsidianStatus();

		let active = true;
		let unlisten: UnlistenFn | null = null;

		void listen<ObsidianNoteUpdatedEvent>(OBSIDIAN_NOTE_UPDATED_EVENT, () => {
			if (!active) {
				return;
			}
			const lectureId = playerStore.mounted?.lecture_id;
			if (lectureId !== undefined) {
				void loadNotesForLecture(lectureId);
			}
			void refreshObsidianStatus();
		}).then((fn) => {
			if (active) {
				unlisten = fn;
			} else {
				fn();
			}
		});

		return () => {
			active = false;
			unlisten?.();
		};
	});

	$effect(() => {
		const onKeyDown = (event: KeyboardEvent): void => {
			if (
				event.repeat ||
				event.ctrlKey ||
				event.altKey ||
				event.metaKey ||
				!playerStore.mounted ||
				overlayStore.hasActiveOverlay ||
				isInteractiveOrEditorTarget(event.target)
			) {
				return;
			}
			const key = event.key.toLowerCase();
			if (key === 'b') {
				event.preventDefault();
				activeTab = 'notes';
				void handleQuickShortcutNote('bookmark');
			} else if (key === 'h') {
				event.preventDefault();
				activeTab = 'notes';
				void handleQuickShortcutNote('highlight');
			}
		};

		window.addEventListener('keydown', onKeyDown);
		return () => {
			window.removeEventListener('keydown', onKeyDown);
		};
	});
</script>

<aside class="flex h-full min-h-0 flex-col bg-transparent">
	<div
		role="tablist"
		aria-label="Lesson workspace tabs"
		class="grid shrink-0 grid-cols-4 border-b border-[var(--border-subtle)] bg-[var(--surface-elevated)]/60 p-1 text-[11px] font-medium"
	>
		<button
			type="button"
			role="tab"
			aria-selected={activeTab === 'notes'}
			onclick={() => {
				activeTab = 'notes';
			}}
			class="flex items-center justify-center gap-1 rounded-[5px] px-1.5 py-1.5 transition-colors {activeTab ===
			'notes'
				? 'bg-[var(--accent-subtle)] text-[var(--accent-primary)]'
				: 'text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]'}"
		>
			<NotebookPen class="h-3.5 w-3.5 shrink-0" />
			<span class="truncate">Notes</span>
		</button>

		<button
			type="button"
			role="tab"
			aria-selected={activeTab === 'ocr'}
			onclick={() => {
				activeTab = 'ocr';
			}}
			class="flex items-center justify-center gap-1 rounded-[5px] px-1.5 py-1.5 transition-colors {activeTab ===
			'ocr'
				? 'bg-[var(--accent-subtle)] text-[var(--accent-primary)]'
				: 'text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]'}"
		>
			<Code2 class="h-3.5 w-3.5 shrink-0" />
			<span class="truncate">OCR</span>
		</button>

		<button
			type="button"
			role="tab"
			aria-selected={activeTab === 'transcript'}
			onclick={() => {
				activeTab = 'transcript';
			}}
			class="flex items-center justify-center gap-1 rounded-[5px] px-1.5 py-1.5 transition-colors {activeTab ===
			'transcript'
				? 'bg-[var(--accent-subtle)] text-[var(--accent-primary)]'
				: 'text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]'}"
		>
			<Subtitles class="h-3.5 w-3.5 shrink-0" />
			<span class="truncate">Script</span>
		</button>

		<button
			type="button"
			role="tab"
			aria-selected={activeTab === 'attachments'}
			onclick={() => {
				activeTab = 'attachments';
			}}
			class="flex items-center justify-center gap-1 rounded-[5px] px-1.5 py-1.5 transition-colors {activeTab ===
			'attachments'
				? 'bg-[var(--accent-subtle)] text-[var(--accent-primary)]'
				: 'text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]'}"
		>
			<Paperclip class="h-3.5 w-3.5 shrink-0" />
			<span class="truncate">Files</span>
		</button>
	</div>

	<div class="flex min-h-0 flex-1 flex-col overflow-y-auto p-3">
		{#if activeTab === 'notes'}
			<div class="flex flex-col gap-3">
				{#if notesErrorMessage}
					<div
						role="alert"
						class="flex items-start justify-between gap-2 rounded-[6px] border border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] px-2.5 py-2 text-xs text-[var(--status-danger)]"
					>
						<div class="flex min-w-0 items-start gap-1.5">
							<TriangleAlert class="mt-0.5 h-3.5 w-3.5 shrink-0" />
							<span class="break-words">{notesErrorMessage}</span>
						</div>
						<button
							type="button"
							aria-label="Dismiss notes error"
							onclick={() => {
								notesErrorMessage = null;
							}}
							class="rounded p-0.5 hover:bg-white/10"
						>
							<X class="h-3 w-3" />
						</button>
					</div>
				{/if}

				{#if notesStatusMessage}
					<div
						class="flex items-center justify-between gap-2 rounded-[6px] border border-[#6CCB5F]/30 bg-[#6CCB5F]/10 px-2.5 py-1.5 text-[11px] text-[var(--status-success)]"
					>
						<span class="break-words">{notesStatusMessage}</span>
						<button
							type="button"
							aria-label="Dismiss status message"
							onclick={() => {
								notesStatusMessage = null;
							}}
							class="rounded p-0.5 hover:bg-white/10"
						>
							<X class="h-3 w-3" />
						</button>
					</div>
				{/if}

				<div class="note-editor fluent-card flex flex-col gap-2 p-2.5">
					<div class="flex items-center justify-between gap-2 text-[11px]">
						<div class="flex items-center gap-1.5">
							<span
								class="rounded border border-[var(--border-subtle)] bg-[var(--surface-base)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--accent-primary)]"
							>
								{formatSeconds(noteDraftTimestampSec ?? currentTimeSec)}
							</span>
							<select
								aria-label="Note type"
								bind:value={noteDraftType}
								class="rounded-[5px] border border-[var(--border-subtle)] bg-[var(--surface-base)] px-1.5 py-0.5 text-[11px] text-[var(--text-primary)] outline-none focus:border-[var(--accent-primary)]"
							>
								<option value="note">Note</option>
								<option value="highlight">Highlight</option>
								<option value="ocr_code">Code OCR</option>
							</select>
						</div>

						<div class="flex items-center gap-1 text-[10px] text-[var(--text-muted)]">
							<span title="Quick bookmark shortcut">B</span>
							<span>·</span>
							<span title="Quick highlight shortcut">H</span>
						</div>
					</div>

					<textarea
						rows="3"
						placeholder={mounted
							? 'Write an anchored Markdown note at this timestamp...'
							: 'Select a lecture to take anchored notes.'}
						disabled={!mounted || savingNote}
						bind:value={noteDraftBody}
						class="w-full resize-y rounded-[5px] border border-[var(--border-subtle)] bg-[var(--surface-base)] px-2 py-1.5 text-xs text-[var(--text-primary)] placeholder:text-[var(--text-muted)] outline-none focus:border-[var(--accent-primary)] disabled:opacity-50"
					></textarea>

					<div class="flex items-center justify-between gap-1.5">
						<div class="flex items-center gap-1">
							<button
								type="button"
								disabled={!mounted || savingNote}
								onclick={() => {
									void handleQuickShortcutNote('bookmark');
								}}
								title="Quick bookmark at current time (Shortcut: B)"
								class="inline-flex items-center gap-1 rounded-[5px] border border-[var(--border-subtle)] bg-[var(--surface-base)] px-2 py-1 text-[11px] text-[var(--text-secondary)] transition-colors hover:border-[var(--border-strong)] hover:text-[var(--text-primary)] disabled:opacity-40"
							>
								<Bookmark class="h-3 w-3" />
								<span>B</span>
							</button>
							<button
								type="button"
								disabled={!mounted || savingNote}
								onclick={() => {
									void handleQuickShortcutNote('highlight');
								}}
								title="Quick transcript highlight (Shortcut: H)"
								class="inline-flex items-center gap-1 rounded-[5px] border border-[var(--border-subtle)] bg-[var(--surface-base)] px-2 py-1 text-[11px] text-[var(--text-secondary)] transition-colors hover:border-[var(--border-strong)] hover:text-[var(--text-primary)] disabled:opacity-40"
							>
								<Highlighter class="h-3 w-3" />
								<span>H</span>
							</button>
						</div>

						<div class="flex items-center gap-1">
							{#if noteEditorId}
								<button
									type="button"
									onclick={resetDraftEditor}
									class="rounded-[5px] border border-[var(--border-subtle)] px-2 py-1 text-[11px] text-[var(--text-secondary)] hover:bg-[var(--surface-hover)]"
								>
									Cancel
								</button>
							{/if}
							<button
								type="button"
								disabled={!mounted || savingNote || noteDraftBody.trim().length === 0}
								onclick={() => {
									void handleSaveNote();
								}}
								class="fluent-btn-accent inline-flex items-center gap-1 rounded-[5px] px-2.5 py-1 text-[11px] font-medium transition-colors disabled:opacity-40"
							>
								<Save class="h-3 w-3" />
								<span>{noteEditorId ? 'Update' : 'Save'}</span>
							</button>
						</div>
					</div>
				</div>

				<div class="flex flex-wrap items-center gap-1.5">
					<button
						type="button"
						disabled={!mounted || realigningNotes}
						onclick={() => {
							void handleRealignNotes();
						}}
						class="inline-flex flex-1 items-center justify-center gap-1.5 rounded-[5px] border border-[var(--border-subtle)] bg-[var(--surface-elevated)] px-2 py-1.5 text-[11px] font-medium text-[var(--text-primary)] transition-colors hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)] disabled:opacity-40"
					>
						<RefreshCw class="h-3 w-3 {realigningNotes ? 'animate-spin' : ''}" />
						<span>Realign Notes</span>
					</button>

					<button
						type="button"
						disabled={!mounted || exportingAnki}
						onclick={() => {
							void handleExportAnki();
						}}
						class="inline-flex flex-1 items-center justify-center gap-1.5 rounded-[5px] border border-[var(--border-subtle)] bg-[var(--surface-elevated)] px-2 py-1.5 text-[11px] font-medium text-[var(--text-primary)] transition-colors hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)] disabled:opacity-40"
					>
						<Download class="h-3 w-3" />
						<span>{exportingAnki ? 'Exporting...' : 'Export Anki'}</span>
					</button>
				</div>

				{#if ankiReport}
					<div
						class="rounded-[6px] border border-[var(--border-subtle)] bg-[var(--surface-base)] p-2 text-[11px] text-[var(--text-secondary)]"
					>
						<p class="font-medium text-[var(--text-primary)]">
							Anki Export ({ankiReport.cards_exported} cards)
						</p>
						<p class="mt-1 truncate font-mono text-[10px]" title={ankiReport.tsv_path}>
							TSV: {ankiReport.tsv_path}
						</p>
						<p class="truncate font-mono text-[10px]" title={ankiReport.apkg_path}>
							APKG: {ankiReport.apkg_path}
						</p>
					</div>
				{/if}

				<div class="fluent-card flex flex-col gap-2 p-2.5">
					<div class="flex items-center justify-between gap-2 text-[11px]">
						<div class="flex items-center gap-1.5 font-medium text-[var(--text-primary)]">
							<FolderSync class="h-3.5 w-3.5 text-[var(--accent-primary)]" />
							<span>Obsidian Vault</span>
						</div>
						<span
							class="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[10px] font-medium {obsidianStatus?.watching
								? 'bg-[#6CCB5F]/15 text-[var(--status-success)]'
								: 'bg-white/[0.06] text-[var(--text-muted)]'}"
						>
							{obsidianStatus?.watching
								? `Watching · ${obsidianStatus.synced_notes}`
								: obsidianStatus?.configured
									? `Configured · ${obsidianStatus.synced_notes}`
									: 'Not connected'}
						</span>
					</div>

					<div class="flex items-center gap-1.5">
						<input
							type="text"
							placeholder="Path to Obsidian vault folder"
							bind:value={vaultPathInput}
							class="min-w-0 flex-1 rounded-[5px] border border-[var(--border-subtle)] bg-[var(--surface-base)] px-2 py-1 text-[11px] text-[var(--text-primary)] placeholder:text-[var(--text-muted)] outline-none focus:border-[var(--accent-primary)]"
						/>
						<button
							type="button"
							disabled={configuringVault || vaultPathInput.trim().length === 0}
							onclick={() => {
								void handleConfigureObsidianVault();
							}}
							class="shrink-0 rounded-[5px] border border-[var(--border-subtle)] bg-[var(--surface-base)] px-2 py-1 text-[11px] font-medium text-[var(--text-primary)] hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)] disabled:opacity-40"
						>
							{configuringVault ? '...' : 'Sync'}
						</button>
					</div>
				</div>

				<div class="flex flex-col gap-2">
					<div class="flex items-center justify-between text-[11px] text-[var(--text-muted)]">
						<span>Anchored Notes</span>
						<span>{notes.length}</span>
					</div>

					{#if !mounted}
						<p class="py-4 text-center text-xs text-[var(--text-muted)]">
							Select a lesson to view and add timestamped notes.
						</p>
					{:else if loadingNotes}
						<p class="py-4 text-center text-xs text-[var(--text-muted)]">Loading notes...</p>
					{:else if notes.length === 0}
						<p class="py-4 text-center text-xs text-[var(--text-muted)]">
							No notes yet. Press <kbd class="rounded border border-white/15 px-1">B</kbd> for a
							bookmark or <kbd class="rounded border border-white/15 px-1">H</kbd> to highlight.
						</p>
					{:else}
						{#each notes as note (note.id)}
							<div class="fluent-card flex flex-col gap-1.5 p-2.5">
								<div class="flex items-center justify-between gap-2">
									<div class="flex items-center gap-1.5">
										<button
											type="button"
											onclick={() => {
												void playerStore.seekTo(note.position_sec);
											}}
											class="rounded border border-[var(--accent-primary)]/35 bg-[var(--accent-subtle)] px-1.5 py-0.5 font-mono text-[10px] font-semibold text-[var(--accent-primary)] hover:bg-[var(--accent-primary)]/25"
										>
											{formatSeconds(note.position_sec)}
										</button>
										<span
											class="rounded border px-1.5 py-0.5 text-[10px] font-medium {NOTE_TYPE_BADGE_CLASSES[
												note.note_type
											]}"
										>
											{NOTE_TYPE_LABELS[note.note_type]}
										</span>
									</div>

									<button
										type="button"
										onclick={() => startEditingNote(note)}
										class="text-[11px] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
									>
										Edit
									</button>
								</div>

								{#if note.transcript_anchor_text}
									<p class="line-clamp-2 border-l-2 border-[var(--border-strong)] pl-2 text-[11px] italic text-[var(--text-muted)]">
										{note.transcript_anchor_text}
									</p>
								{/if}

								<p class="whitespace-pre-wrap break-words text-xs leading-relaxed text-[var(--text-primary)]">
									{note.markdown_body}
								</p>
							</div>
						{/each}
					{/if}
				</div>
			</div>
		{:else if activeTab === 'ocr'}
			<div class="flex flex-col gap-3">
				<div class="flex flex-col gap-2">
					<button
						type="button"
						disabled={!mounted || ocrBusy}
						onclick={() => {
							void runCodeOcr(null);
						}}
						class="fluent-btn-accent inline-flex items-center justify-center gap-1.5 rounded-[6px] px-3 py-2 text-xs font-medium transition-colors disabled:opacity-40"
					>
						<Camera class="h-3.5 w-3.5" />
						<span>
							{ocrBusy
								? 'Running Offline OCR...'
								: `Capture Frame @ ${formatSeconds(currentTimeSec)}`}
						</span>
					</button>

					<label
						ondragover={(event) => {
							event.preventDefault();
							ocrDragActive = true;
						}}
						ondragleave={() => {
							ocrDragActive = false;
						}}
						ondrop={handleOcrDrop}
						class="flex cursor-pointer flex-col items-center justify-center gap-1.5 rounded-[8px] border border-dashed px-3 py-4 text-center transition-colors {ocrDragActive
							? 'border-[var(--accent-primary)] bg-[var(--accent-subtle)]'
							: 'border-[var(--border-strong)] bg-[var(--surface-elevated)]/60 hover:border-[var(--accent-primary)]/60'} {!mounted
							? 'pointer-events-none opacity-45'
							: ''}"
					>
						<Upload class="h-4 w-4 text-[var(--accent-primary)]" />
						<span class="text-xs font-medium text-[var(--text-primary)]">
							Drop PNG/JPEG code frame or click to upload
						</span>
						<span class="text-[11px] text-[var(--text-muted)]">
							WinRT OCR primary · pure-Rust ocrs fallback
						</span>
						<input
							type="file"
							accept="image/png,image/jpeg"
							disabled={!mounted || ocrBusy}
							onchange={handleOcrFileInputChange}
							class="sr-only"
						/>
					</label>
				</div>

				{#if ocrDrmWarning}
					<div
						role="alert"
						class="flex items-start gap-2 rounded-[6px] border border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] p-2.5 text-xs text-[var(--status-warning)]"
					>
						<ShieldAlert class="mt-0.5 h-4 w-4 shrink-0" />
						<div class="space-y-1">
							<p class="font-semibold">DRM Black Frame Detected</p>
							<p class="leading-relaxed opacity-90">{ocrDrmWarning}</p>
						</div>
					</div>
				{/if}

				{#if ocrError}
					<div
						role="alert"
						class="flex items-start gap-2 rounded-[6px] border border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] p-2.5 text-xs text-[var(--status-danger)]"
					>
						<TriangleAlert class="mt-0.5 h-3.5 w-3.5 shrink-0" />
						<span class="break-words">{ocrError}</span>
					</div>
				{/if}

				{#if ocrResult}
					<div class="fluent-card flex flex-col gap-2 p-2.5">
						<div class="flex items-center justify-between gap-2">
							<div class="flex items-center gap-1.5 text-[11px]">
								<FileCode2 class="h-3.5 w-3.5 text-[var(--accent-primary)]" />
								<span class="font-mono text-[10px] uppercase text-[var(--text-secondary)]">
									{ocrResult.engine_used}
								</span>
								<span class="text-[var(--text-muted)]">·</span>
								<span class="font-mono text-[10px] text-[var(--text-secondary)]">
									{formatSeconds(ocrResult.timestamp_sec)}
								</span>
							</div>

							<button
								type="button"
								onclick={() => {
									void handleCopyOcrText();
								}}
								class="inline-flex items-center gap-1 rounded-[5px] border border-[var(--border-subtle)] bg-[var(--surface-base)] px-2 py-1 text-[11px] font-medium text-[var(--text-primary)] hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)]"
							>
								{#if ocrCopied}
									<Check class="h-3 w-3 text-[var(--status-success)]" />
									<span>Copied</span>
								{:else}
									<Copy class="h-3 w-3" />
									<span>Copy</span>
								{/if}
							</button>
						</div>

						{#if ocrResult.extracted_text.trim().length > 0}
							<pre
								class="max-h-72 overflow-auto rounded-[5px] border border-[var(--border-subtle)] bg-[var(--surface-base)] p-2.5 font-mono text-[11px] leading-relaxed text-[var(--text-primary)] select-text"
							><code>{ocrResult.extracted_text}</code></pre>
						{:else}
							<p class="text-xs text-[var(--text-muted)]">
								No code text detected in this frame.
							</p>
						{/if}

						{#if ocrResult.saved_note_id}
							<p class="text-[11px] text-[var(--status-success)]">
								Saved as an anchored Code OCR note.
							</p>
						{/if}
					</div>
				{:else if !mounted}
					<p class="py-4 text-center text-xs text-[var(--text-muted)]">
						Mount a lecture to capture and extract on-screen code snippets.
					</p>
				{/if}
			</div>
		{:else if activeTab === 'transcript'}
			<div class="flex flex-col gap-3">
				<div class="flex items-center justify-between gap-1.5">
					<div class="flex min-w-0 flex-1 items-center gap-1.5">
						<select
							aria-label="Primary subtitle language"
							disabled={!mounted || loadingSubtitles}
							value={primaryLang}
							onchange={(event) => {
								const next = event.currentTarget.value;
								primaryLang = next;
								if (mounted) {
									void loadSubtitlesForLecture(mounted.lecture_id, next, secondaryLang);
								}
							}}
							class="min-w-0 flex-1 rounded-[5px] border border-[var(--border-subtle)] bg-[var(--surface-base)] px-2 py-1 text-[11px] text-[var(--text-primary)] outline-none focus:border-[var(--accent-primary)]"
						>
							{#if availableLangs.length === 0}
								<option value={primaryLang}>{primaryLang.toUpperCase()}</option>
							{:else}
								{#each availableLangs as lang (lang)}
									<option value={lang}>{lang.toUpperCase()}</option>
								{/each}
							{/if}
						</select>

						<select
							aria-label="Secondary subtitle language"
							disabled={!mounted || loadingSubtitles}
							value={secondaryLang}
							onchange={(event) => {
								const next = event.currentTarget.value;
								secondaryLang = next;
								if (mounted) {
									void loadSubtitlesForLecture(mounted.lecture_id, primaryLang, next);
								}
							}}
							class="min-w-0 flex-1 rounded-[5px] border border-[var(--border-subtle)] bg-[var(--surface-base)] px-2 py-1 text-[11px] text-[var(--text-primary)] outline-none focus:border-[var(--accent-primary)]"
						>
							<option value="">No 2nd lang</option>
							{#each availableLangs as lang (lang)}
								<option value={lang}>{lang.toUpperCase()}</option>
							{/each}
						</select>
					</div>

					<button
						type="button"
						disabled={!mounted}
						onclick={() => {
							showWaveformSync = !showWaveformSync;
						}}
						title="Two-Point Waveform Sync"
						class="inline-flex shrink-0 items-center gap-1 rounded-[5px] border px-2 py-1 text-[11px] font-medium transition-colors {showWaveformSync
							? 'border-[var(--accent-primary)]/40 bg-[var(--accent-subtle)] text-[var(--accent-primary)]'
							: 'border-[var(--border-subtle)] bg-[var(--surface-elevated)] text-[var(--text-secondary)] hover:text-[var(--text-primary)]'}"
					>
						<SlidersHorizontal class="h-3 w-3" />
						<span>Sync</span>
					</button>
				</div>

				{#if showWaveformSync}
					<div class="fluent-card flex flex-col gap-2 p-2.5 text-[11px]">
						<div class="flex items-center justify-between">
							<span class="font-medium text-[var(--text-primary)]">Two-Point Waveform Sync</span>
							<span class="font-mono text-[10px] text-[var(--text-muted)]">seconds</span>
						</div>

						<div class="grid grid-cols-2 gap-1.5">
							<label class="flex flex-col gap-1">
								<span class="text-[10px] text-[var(--text-muted)]">Anchor 1 Orig (s)</span>
								<input
									type="number"
									step="0.1"
									min="0"
									bind:value={syncFirstOriginalSec}
									class="rounded-[5px] border border-[var(--border-subtle)] bg-[var(--surface-base)] px-2 py-1 text-[11px] text-[var(--text-primary)] outline-none focus:border-[var(--accent-primary)]"
								/>
							</label>
							<label class="flex flex-col gap-1">
								<span class="text-[10px] text-[var(--text-muted)]">Anchor 1 Target (s)</span>
								<input
									type="number"
									step="0.1"
									min="0"
									bind:value={syncFirstTargetSec}
									class="rounded-[5px] border border-[var(--border-subtle)] bg-[var(--surface-base)] px-2 py-1 text-[11px] text-[var(--text-primary)] outline-none focus:border-[var(--accent-primary)]"
								/>
							</label>
							<label class="flex flex-col gap-1">
								<span class="text-[10px] text-[var(--text-muted)]">Anchor 2 Orig (s)</span>
								<input
									type="number"
									step="0.1"
									min="0"
									bind:value={syncSecondOriginalSec}
									class="rounded-[5px] border border-[var(--border-subtle)] bg-[var(--surface-base)] px-2 py-1 text-[11px] text-[var(--text-primary)] outline-none focus:border-[var(--accent-primary)]"
								/>
							</label>
							<label class="flex flex-col gap-1">
								<span class="text-[10px] text-[var(--text-muted)]">Anchor 2 Target (s)</span>
								<input
									type="number"
									step="0.1"
									min="0"
									bind:value={syncSecondTargetSec}
									class="rounded-[5px] border border-[var(--border-subtle)] bg-[var(--surface-base)] px-2 py-1 text-[11px] text-[var(--text-primary)] outline-none focus:border-[var(--accent-primary)]"
								/>
							</label>
						</div>

						<div class="flex items-center justify-between gap-1.5">
							<div class="flex items-center gap-1">
								<button
									type="button"
									onclick={() => {
										syncFirstTargetSec = currentTimeSec.toFixed(1);
									}}
									class="rounded border border-[var(--border-subtle)] bg-[var(--surface-base)] px-1.5 py-0.5 text-[10px] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
								>
									Now → T1
								</button>
								<button
									type="button"
									onclick={() => {
										syncSecondTargetSec = currentTimeSec.toFixed(1);
									}}
									class="rounded border border-[var(--border-subtle)] bg-[var(--surface-base)] px-1.5 py-0.5 text-[10px] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
								>
									Now → T2
								</button>
							</div>

							<button
								type="button"
								disabled={!mounted || syncingSubtitles}
								onclick={() => {
									void handleApplyWaveformSync();
								}}
								class="fluent-btn-accent rounded-[5px] px-2.5 py-1 text-[11px] font-medium disabled:opacity-40"
							>
								{syncingSubtitles ? 'Syncing...' : 'Apply Sync'}
							</button>
						</div>
					</div>
				{/if}

				{#if subtitleError}
					<div
						role="alert"
						class="flex items-start gap-2 rounded-[6px] border border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] p-2 text-xs text-[var(--status-danger)]"
					>
						<TriangleAlert class="mt-0.5 h-3.5 w-3.5 shrink-0" />
						<span class="break-words">{subtitleError}</span>
					</div>
				{/if}

				{#if syncStatusMessage}
					<div
						class="rounded-[6px] border border-[#6CCB5F]/30 bg-[#6CCB5F]/10 px-2.5 py-1.5 text-[11px] text-[var(--status-success)]"
					>
						{syncStatusMessage}
					</div>
				{/if}

				<div class="fluent-card flex flex-col gap-2 p-2.5">
					<div class="flex items-center justify-between gap-2 text-[11px]">
						<div class="flex items-center gap-1.5 font-medium text-[var(--text-primary)]">
							<Mic class="h-3.5 w-3.5 text-[var(--accent-primary)]" />
							<span>Offline Whisper Transcribe</span>
						</div>
						{#if whisperProgress}
							<span class="font-mono text-[10px] text-[var(--accent-primary)]">
								{whisperProgress.percent}%
							</span>
						{/if}
					</div>

					<div class="flex items-center gap-1.5">
						<select
							aria-label="Whisper model size"
							disabled={whisperBusy || !canRunWhisper}
							bind:value={whisperModelSize}
							class="min-w-0 flex-1 rounded-[5px] border border-[var(--border-subtle)] bg-[var(--surface-base)] px-2 py-1 text-[11px] text-[var(--text-primary)] outline-none focus:border-[var(--accent-primary)] disabled:opacity-45"
						>
							{#each WHISPER_MODEL_OPTIONS as option (option.value)}
								<option value={option.value}>{option.label}</option>
							{/each}
						</select>

						<button
							type="button"
							disabled={whisperBusy || !canRunWhisper}
							onclick={() => {
								void handleRunOfflineWhisper();
							}}
							class="fluent-btn-accent shrink-0 rounded-[5px] px-2.5 py-1 text-[11px] font-medium disabled:opacity-40"
						>
							{whisperBusy ? 'Transcribing...' : 'Transcribe'}
						</button>
					</div>

					{#if mounted && !canRunWhisper}
						<p class="text-[10px] text-[var(--text-muted)]">
							{mounted.is_drm_protected
								? 'DRM-protected lectures are live-only and cannot be transcribed offline.'
								: 'Download this lecture offline to enable local whisper.cpp transcription.'}
						</p>
					{/if}

					{#if whisperProgress}
						<div class="flex flex-col gap-1">
							<div
								role="progressbar"
								aria-label="Offline Whisper transcription progress"
								aria-valuenow={whisperProgress.percent}
								aria-valuemin={0}
								aria-valuemax={100}
								class="h-1.5 w-full overflow-hidden rounded-full bg-white/[0.08]"
							>
								<div
									class="h-full rounded-full bg-[var(--accent-primary)] transition-[width] duration-200"
									style="width: {Math.max(0, Math.min(100, whisperProgress.percent))}%"
								></div>
							</div>
							<p class="truncate text-[10px] text-[var(--text-secondary)]" title={whisperProgress.message}>
								{whisperProgress.message}
							</p>
						</div>
					{/if}

					{#if whisperError}
						<div
							role="alert"
							class="flex items-start justify-between gap-2 rounded-[6px] border border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] px-2 py-1.5 text-[11px] text-[var(--status-danger)]"
						>
							<div class="flex min-w-0 items-start gap-1.5">
								<TriangleAlert class="mt-0.5 h-3 w-3 shrink-0" />
								<span class="break-words">{whisperError}</span>
							</div>
							<button
								type="button"
								aria-label="Dismiss Whisper error"
								onclick={() => {
									whisperError = null;
								}}
								class="rounded p-0.5 hover:bg-white/10"
							>
								<X class="h-3 w-3" />
							</button>
						</div>
					{/if}
				</div>

				{#if !mounted}
					<p class="py-4 text-center text-xs text-[var(--text-muted)]">
						Select a lecture to browse its repaired dual-language transcript.
					</p>
				{:else if loadingSubtitles}
					<p class="py-4 text-center text-xs text-[var(--text-muted)]">Loading transcript...</p>
				{:else if primaryCues.length === 0}
					<p class="py-4 text-center text-xs text-[var(--text-muted)]">
						No subtitles ingested for this lecture yet.
					</p>
				{:else}
					<div class="flex flex-col gap-1.5">
						{#each primaryCues as cue (cue.id)}
							{@const isActive = activePrimaryCue?.id === cue.id}
							{@const secondaryMatch = findSecondaryCueForTimestamp(secondaryCues, cue.start_ms)}
							<button
								type="button"
								onclick={() => {
									void playerStore.seekTo(cue.start_ms / 1000);
								}}
								class="flex flex-col gap-1 rounded-[6px] border px-2.5 py-2 text-left transition-colors {isActive
									? 'border-[var(--accent-primary)]/45 bg-[var(--accent-subtle)]'
									: 'border-[var(--border-subtle)] bg-[var(--surface-elevated)]/60 hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)]'}"
							>
								<span class="font-mono text-[10px] text-[var(--accent-primary)]">
									{formatSeconds(cue.start_ms / 1000)}
								</span>
								<span class="text-xs leading-snug text-[var(--text-primary)]">
									{cueDisplayText(cue)}
								</span>
								{#if secondaryMatch}
									<span class="text-[11px] leading-snug text-[var(--text-secondary)]">
										{secondaryMatch}
									</span>
								{/if}
							</button>
						{/each}
					</div>
				{/if}
			</div>
		{:else}
			<div class="flex flex-col gap-2">
				{#if !mounted}
					<p class="py-4 text-center text-xs text-[var(--text-muted)]">
						Select a lecture to inspect supplementary attachments.
					</p>
				{:else if parsedAttachments.length === 0}
					<p class="py-4 text-center text-xs text-[var(--text-muted)]">
						No supplementary files attached to this lecture.
					</p>
				{:else}
					{#each parsedAttachments as item (item.id)}
						<div class="fluent-card flex items-start justify-between gap-2 p-2.5">
							<div class="min-w-0 flex-1 space-y-0.5">
								<p class="truncate text-xs font-medium text-[var(--text-primary)]">
									{item.title}
								</p>
								{#if item.filename && item.filename !== item.title}
									<p class="truncate font-mono text-[10px] text-[var(--text-muted)]">
										{item.filename}
									</p>
								{/if}
								{#if item.assetType}
									<span
										class="inline-block rounded border border-[var(--border-subtle)] bg-[var(--surface-base)] px-1.5 py-0.5 text-[10px] text-[var(--text-secondary)]"
									>
										{item.assetType}
									</span>
								{/if}
							</div>

							{#if item.url}
								<a
									href={item.url}
									target="_blank"
									rel="noreferrer noopener"
									aria-label={`Open ${item.title}`}
									class="inline-flex shrink-0 items-center gap-1 rounded-[5px] border border-[var(--border-subtle)] bg-[var(--surface-base)] px-2 py-1 text-[11px] text-[var(--accent-primary)] hover:border-[var(--border-strong)] hover:bg-[var(--surface-hover)]"
								>
									<ExternalLink class="h-3 w-3" />
									<span>Open</span>
								</a>
							{/if}
						</div>
					{/each}
				{/if}
			</div>
		{/if}
	</div>
</aside>
