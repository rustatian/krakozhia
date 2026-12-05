package webui

import (
	"errors"
	"net/http"
	"net/url"
	"slices"
	"strings"

	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

func buildResourcesURL(project, language, topic, query string) string {
	v := url.Values{}
	if project != "" {
		v.Set("project", project)
	}
	if language != "" {
		v.Set("language", language)
	}
	if topic != "" {
		v.Set("topic", topic)
	}
	if query != "" {
		v.Set("q", query)
	}
	if encoded := v.Encode(); encoded != "" {
		return "/resources?" + encoded
	}
	return "/resources"
}

func resolveResourceTopicFilter(rawTopic string) (viewTopic string, filterTopics []string, err error) {
	trimmed := strings.TrimSpace(rawTopic)
	if trimmed == "" || strings.EqualFold(trimmed, "all") {
		return "", nil, nil
	}
	canonical, err := store.NormalizeResourceTopic(trimmed)
	if err != nil {
		return "", nil, err
	}
	return canonical, []string{canonical}, nil
}

func (u *UI) renderResources(w http.ResponseWriter, r *http.Request, rawProject, rawLanguage, rawTopic, query string, partial bool) {
	ctx := r.Context()
	viewProject, filterProject, generalOnly, err := u.resolveLearningProjectFilter(ctx, rawProject)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	viewLang, filterLangs, langAgnosticOnly, err := resolveLearningLanguageFilter(rawLanguage)
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	viewTopic, filterTopics, err := resolveResourceTopicFilter(rawTopic)
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}

	rows, err := u.store.ListResources(ctx, &store.ResourceFilter{
		Project:              filterProject,
		GeneralOnly:          generalOnly,
		Languages:            filterLangs,
		LanguageAgnosticOnly: langAgnosticOnly,
		Topics:               filterTopics,
		Query:                query,
		Limit:                500,
	})
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	summaries, err := u.store.ListProjectSummaries(ctx)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	storedLanguages, err := u.store.ListResourceLanguages(ctx)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	storedTopics, err := u.store.ListResourceTopics(ctx)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}

	projects := make([]string, 0, len(summaries)+1)
	for _, p := range summaries {
		if p.Project != "" {
			projects = append(projects, p.Project)
		}
	}
	for _, res := range rows {
		if res.Project != "" {
			projects = append(projects, res.Project)
		}
	}
	if viewProject != "" && viewProject != "general" {
		projects = append(projects, viewProject)
	}
	slices.Sort(projects)
	projects = slices.Compact(projects)

	languages := slices.Clone(storedLanguages)
	if viewLang != "" && viewLang != "none" {
		languages = append(languages, viewLang)
	}
	slices.Sort(languages)
	languages = slices.Compact(languages)

	topics := slices.Clone(storedTopics)
	if viewTopic != "" {
		topics = append(topics, viewTopic)
	}
	slices.Sort(topics)
	topics = slices.Compact(topics)

	data := map[string]any{
		"Title":     "Resources - krakozhia",
		"Nav":       "resources",
		"Project":   viewProject,
		"Projects":  projects,
		"Language":  viewLang,
		"Languages": languages,
		"Topic":     viewTopic,
		"Topics":    topics,
		"Query":     query,
		"Resources": rows,
	}
	if partial {
		u.render(w, "resources_live", data)
		return
	}
	u.render(w, "resources", data)
}

func (u *UI) handleResources(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	u.renderResources(w, r, q.Get("project"), q.Get("language"), q.Get("topic"), strings.TrimSpace(q.Get("q")), isHTMX(r))
}

func (u *UI) respondResourcesPost(w http.ResponseWriter, r *http.Request) {
	rawProject := r.PostFormValue("filter_project")
	rawLanguage := r.PostFormValue("filter_language")
	rawTopic := r.PostFormValue("filter_topic")
	query := strings.TrimSpace(r.PostFormValue("q"))
	if isHTMX(r) {
		u.renderResources(w, r, rawProject, rawLanguage, rawTopic, query, true)
		return
	}
	viewProject, _, _, err := u.resolveLearningProjectFilter(r.Context(), rawProject)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	viewLang, _, _, err := resolveLearningLanguageFilter(rawLanguage)
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	viewTopic, _, err := resolveResourceTopicFilter(rawTopic)
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	http.Redirect(w, r, buildResourcesURL(viewProject, viewLang, viewTopic, query), http.StatusSeeOther)
}

func (u *UI) handleResourceSave(w http.ResponseWriter, r *http.Request) {
	if !u.parseLearningForm(w, r) {
		return
	}
	langs, err := store.ParseLearningLanguages(r.PostFormValue("languages"))
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	topics, err := store.ParseResourceTopics(r.PostFormValue("topics"))
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	in := store.SaveResourceInput{
		ID:          r.PostFormValue("id"),
		Project:     r.PostFormValue("project"),
		Languages:   langs,
		Topics:      topics,
		Title:       r.PostFormValue("title"),
		URL:         r.PostFormValue("url"),
		WhenToRead:  r.PostFormValue("when_to_read"),
		Notes:       r.PostFormValue("notes"),
		SourceAgent: "webui",
	}
	if _, err := u.store.SaveResource(r.Context(), &in); err != nil {
		if _, ok := errors.AsType[*secrets.FindingsError](err); ok {
			http.Error(w, err.Error(), http.StatusUnprocessableEntity)
			return
		}
		if errors.Is(err, store.ErrInvalidInput) {
			http.Error(w, err.Error(), http.StatusBadRequest)
			return
		}
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	u.respondResourcesPost(w, r)
}

func (u *UI) handleResourceDelete(w http.ResponseWriter, r *http.Request) {
	if !u.parseLearningForm(w, r) {
		return
	}
	id := strings.TrimSpace(r.PostFormValue("id"))
	if id == "" {
		http.Error(w, "id is required", http.StatusBadRequest)
		return
	}
	err := u.store.DeleteResource(r.Context(), id)
	if errors.Is(err, store.ErrNotFound) {
		http.NotFound(w, r)
		return
	}
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	u.respondResourcesPost(w, r)
}
