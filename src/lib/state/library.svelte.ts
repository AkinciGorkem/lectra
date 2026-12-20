import { isTauri } from '@tauri-apps/api/core';
import {
	getCourseCurriculum,
	queryCourses,
	resetCourseProgress,
	toggleSectionPruned,
	updateRoadmapOrder
} from '../ipc';
import {
	formatAppError,
	type CourseCurriculumDto,
	type CourseFilterDto,
	type CourseSummaryDto
} from '../types';
import { overlayStore, type OverlayStore } from './overlay.svelte';

export type AppView = 'workspace' | 'library' | 'analytics';

const NON_WORKSPACE_OVERLAY_ID = 'view-non-workspace';

export function normalizeCompletionPercent(ratio: number): number {
	if (!Number.isFinite(ratio) || ratio <= 0) {
		return 0;
	}
	const percent = ratio > 1 ? ratio : ratio * 100;
	return Math.min(100, Math.max(0, Math.round(percent)));
}

export function formatCourseDuration(totalSec: number): string {
	if (!Number.isFinite(totalSec) || totalSec <= 0) {
		return '0m';
	}
	const totalMin = Math.round(totalSec / 60);
	if (totalMin < 1) {
		return '<1m';
	}
	const hours = Math.floor(totalMin / 60);
	const mins = totalMin % 60;
	if (hours === 0) {
		return `${mins}m`;
	}
	return mins === 0 ? `${hours}h` : `${hours}h ${mins}m`;
}

export function formatLectureDuration(totalSec: number): string {
	const clamped = Math.max(0, Math.floor(Number.isFinite(totalSec) ? totalSec : 0));
	const hours = Math.floor(clamped / 3600);
	const minutes = Math.floor((clamped % 3600) / 60);
	const seconds = clamped % 60;
	const mm = String(minutes).padStart(2, '0');
	const ss = String(seconds).padStart(2, '0');
	return hours > 0 ? `${hours}:${mm}:${ss}` : `${mm}:${ss}`;
}

export class LibraryStore {
	activeView = $state<AppView>('workspace');
	courses = $state<CourseSummaryDto[]>([]);
	selectedCourseId = $state<number | null>(null);
	selectedAccountId = $state<string | null>(null);
	curriculum = $state<CourseCurriculumDto | null>(null);
	filter = $state<CourseFilterDto>({
		account_id: null,
		search: '',
		drm_only: false,
		offline_only: false,
		min_rating: null,
		sort_by: 'last_accessed'
	});
	sidebarOpen = $state(true);
	loadingCourses = $state(false);
	loadingCurriculum = $state(false);
	mutating = $state(false);
	errorMessage = $state<string | null>(null);

	selectedCourse = $derived.by<CourseSummaryDto | null>(() => {
		if (
			this.curriculum &&
			this.curriculum.course.id === this.selectedCourseId &&
			this.curriculum.course.account_id === this.selectedAccountId
		) {
			return this.curriculum.course;
		}
		if (this.selectedCourseId === null) {
			return null;
		}
		return (
			this.courses.find(
				(course) =>
					course.id === this.selectedCourseId &&
					(this.selectedAccountId === null || course.account_id === this.selectedAccountId)
			) ?? null
		);
	});

	totalMissingFiles = $derived(
		this.courses.reduce((sum, course) => sum + course.missing_files_count, 0)
	);

	private coursesRequestId = 0;
	private curriculumRequestId = 0;

	constructor(private readonly overlays: OverlayStore = overlayStore) {}

	dismissError(): void {
		this.errorMessage = null;
	}

	setView(view: AppView): void {
		if (this.activeView === view) {
			return;
		}
		this.activeView = view;
		if (view === 'workspace') {
			this.overlays.closeOverlay(NON_WORKSPACE_OVERLAY_ID);
		} else {
			this.overlays.openOverlay(NON_WORKSPACE_OVERLAY_ID);
		}
	}

	toggleSidebar(): void {
		this.sidebarOpen = !this.sidebarOpen;
	}

	setSidebarOpen(open: boolean): void {
		this.sidebarOpen = open;
	}

	activateAccount(id: string | null): void {
		if (this.filter.account_id === id) return;

		this.coursesRequestId += 1;
		this.curriculumRequestId += 1;
		this.loadingCourses = false;
		this.loadingCurriculum = false;
		this.errorMessage = null;
		this.selectedCourseId = null;
		this.selectedAccountId = null;
		this.courses = [];
		this.curriculum = null;
		this.filter = {
			account_id: id,
			search: '',
			drm_only: false,
			offline_only: false,
			min_rating: null,
			sort_by: this.filter.sort_by
		};
		if (id !== null) void this.loadCourses();
	}

	setFilter(patch: Partial<Omit<CourseFilterDto, 'account_id'>>): void {
		this.filter = { ...this.filter, ...patch };
		void this.loadCourses();
	}

	async refreshAfterSync(accountId: string): Promise<void> {
		const filter = this.filter;
		if (filter.account_id !== accountId) return;
		const courseId = this.selectedCourseId;
		const selectionRequest = this.curriculumRequestId;
		await this.loadCourses();
		if (
			this.filter === filter &&
			this.curriculumRequestId === selectionRequest &&
			courseId !== null &&
			this.selectedCourseId === courseId &&
			this.selectedAccountId === accountId
		) {
			await this.selectCourse(courseId, accountId, false);
		}
	}

	async loadCourses(): Promise<CourseSummaryDto[]> {
		const filter = this.filter;
		if (!isTauri() || !filter.account_id) {
			return this.courses;
		}

		const requestId = ++this.coursesRequestId;
		this.loadingCourses = true;
		this.errorMessage = null;

		try {
			const loaded = await queryCourses({
				account_id: filter.account_id,
				search: filter.search?.trim() || null,
				drm_only: filter.drm_only ? true : null,
				offline_only: filter.offline_only ? true : null,
				min_rating: filter.min_rating ?? null,
				sort_by: filter.sort_by ?? 'last_accessed',
				limit: filter.limit,
				offset: filter.offset
			});

			if (requestId !== this.coursesRequestId) {
				return this.courses;
			}

			this.courses = loaded;
			return loaded;
		} catch (err: unknown) {
			if (requestId === this.coursesRequestId) {
				this.errorMessage = formatAppError(err);
			}
			return this.courses;
		} finally {
			if (requestId === this.coursesRequestId) {
				this.loadingCourses = false;
			}
		}
	}

	async selectCourse(
		courseId: number,
		accountId: string,
		openWorkspace = true
	): Promise<CourseCurriculumDto | null> {
		if (this.selectedCourseId !== courseId || this.selectedAccountId !== accountId) {
			this.curriculum = null;
		}
		this.selectedCourseId = courseId;
		this.selectedAccountId = accountId;

		if (openWorkspace) {
			this.sidebarOpen = true;
			this.setView('workspace');
		}

		if (!isTauri()) {
			return null;
		}

		const requestId = ++this.curriculumRequestId;
		this.loadingCurriculum = true;
		this.errorMessage = null;

		try {
			const loaded = await getCourseCurriculum(courseId, accountId);
			if (requestId !== this.curriculumRequestId) {
				return this.curriculum;
			}
			this.curriculum = loaded;
			this.patchCourseSummary(loaded.course);
			return loaded;
		} catch (err: unknown) {
			if (requestId === this.curriculumRequestId) {
				this.errorMessage = formatAppError(err);
			}
			return null;
		} finally {
			if (requestId === this.curriculumRequestId) {
				this.loadingCurriculum = false;
			}
		}
	}

	async togglePruneSection(sectionId: number, pruned: boolean): Promise<number | null> {
		if (!isTauri()) {
			return null;
		}

		this.mutating = true;
		this.errorMessage = null;

		try {
			const updatedRatio = await toggleSectionPruned(sectionId, pruned);

			if (this.curriculum) {
				const updatedCourse: CourseSummaryDto = {
					...this.curriculum.course,
					completion_ratio: updatedRatio
				};
				this.curriculum = {
					course: updatedCourse,
					sections: this.curriculum.sections.map((section) =>
						section.id === sectionId ? { ...section, is_pruned: pruned } : section
					)
				};
				this.patchCourseSummary(updatedCourse);
			}

			return updatedRatio;
		} catch (err: unknown) {
			this.errorMessage = formatAppError(err);
			return null;
		} finally {
			this.mutating = false;
		}
	}

	async resetProgress(courseId: number, accountId: string): Promise<boolean> {
		if (!isTauri()) {
			return false;
		}

		this.mutating = true;
		this.errorMessage = null;

		try {
			await resetCourseProgress(courseId, accountId);

			if (
				this.curriculum &&
				this.curriculum.course.id === courseId &&
				this.curriculum.course.account_id === accountId
			) {
				const updatedCourse: CourseSummaryDto = {
					...this.curriculum.course,
					completion_ratio: 0,
					completed_lectures: 0
				};
				this.curriculum = {
					course: updatedCourse,
					sections: this.curriculum.sections.map((section) => ({
						...section,
						lectures: section.lectures.map((lecture) => ({
							...lecture,
							last_position_sec: 0,
							is_completed: false
						}))
					}))
				};
				this.patchCourseSummary(updatedCourse);
			} else {
				this.courses = this.courses.map((course) =>
					course.id === courseId && course.account_id === accountId
						? { ...course, completion_ratio: 0, completed_lectures: 0 }
						: course
				);
			}

			return true;
		} catch (err: unknown) {
			this.errorMessage = formatAppError(err);
			return false;
		} finally {
			this.mutating = false;
		}
	}

	async moveCourseInRoadmap(courseId: number, direction: 'up' | 'down'): Promise<boolean> {
		const target = this.courses.find((course) => course.id === courseId);
		if (!target || !isTauri()) {
			return false;
		}

		this.mutating = true;
		this.errorMessage = null;

		try {
			const accountCourses = await queryCourses({
				account_id: target.account_id,
				sort_by: 'roadmap_order'
			});

			const orderedIds = accountCourses.map((course) => course.id);
			const currentIndex = orderedIds.indexOf(courseId);
			if (currentIndex === -1) {
				return false;
			}

			const swapIndex = direction === 'up' ? currentIndex - 1 : currentIndex + 1;
			if (swapIndex < 0 || swapIndex >= orderedIds.length) {
				return false;
			}

			const currentVal = orderedIds[currentIndex];
			const swapVal = orderedIds[swapIndex];
			if (currentVal === undefined || swapVal === undefined) {
				return false;
			}
			orderedIds[currentIndex] = swapVal;
			orderedIds[swapIndex] = currentVal;

			await updateRoadmapOrder(target.account_id, orderedIds);
			await this.loadCourses();

			if (
				this.curriculum &&
				this.curriculum.course.account_id === target.account_id
			) {
				const refreshed = this.courses.find(
					(c) =>
						c.id === this.curriculum?.course.id &&
						c.account_id === this.curriculum?.course.account_id
				);
				if (refreshed) {
					this.curriculum = { ...this.curriculum, course: refreshed };
				}
			}

			return true;
		} catch (err: unknown) {
			this.errorMessage = formatAppError(err);
			return false;
		} finally {
			this.mutating = false;
		}
	}

	private patchCourseSummary(updated: CourseSummaryDto): void {
		this.courses = this.courses.map((course) =>
			course.id === updated.id && course.account_id === updated.account_id ? updated : course
		);
	}
}

export const libraryStore = new LibraryStore();
