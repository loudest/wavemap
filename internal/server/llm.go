package server

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math"
	"net"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"time"

	"wavemap/internal/model"
)

const (
	maxLLMResponseBytes = 256 * 1024
)

type loopbackEndpoint struct {
	DisplayBase string
	HostHeader  string
	ConnectAddr string
	Port        int
}

// parseLoopbackEndpoint strictly validates a loopback-only OpenAI-compatible HTTP endpoint.
func parseLoopbackEndpoint(raw string) (loopbackEndpoint, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" || len(trimmed) > 256 {
		return loopbackEndpoint{}, errors.New("local LLM endpoint must be a non-empty loopback HTTP URL")
	}
	for i := 0; i < len(trimmed); i++ {
		b := trimmed[i]
		if b <= 0x20 || b == 0x7f || b == '@' || b == '?' || b == '#' || b == '\\' {
			return loopbackEndpoint{}, errors.New("local LLM endpoint contains forbidden characters")
		}
	}
	u, err := url.Parse(trimmed)
	if err != nil || strings.ToLower(u.Scheme) != "http" || u.User != nil || u.Host == "" {
		return loopbackEndpoint{}, errors.New("local LLM endpoint must use http:// on loopback (127.0.0.1, localhost, or [::1])")
	}
	if strings.Contains(trimmed, "%") {
		return loopbackEndpoint{}, errors.New("local LLM endpoint must not contain percent-encoded characters")
	}
	if strings.HasSuffix(u.Host, ":") {
		return loopbackEndpoint{}, errors.New("port must be between 1 and 65535")
	}
	normPath := strings.TrimRight(u.Path, "/")
	switch normPath {
	case "", "/v1", "/v1/chat/completions", "/v1/models":
	default:
		return loopbackEndpoint{}, errors.New("local LLM endpoint path must be empty, /v1, or /v1/chat/completions")
	}

	host := strings.ToLower(u.Hostname())
	portStr := u.Port()
	if portStr == "" {
		portStr = "80"
	}
	port, err := strconv.Atoi(portStr)
	if err != nil || port < 1 || port > 65535 {
		return loopbackEndpoint{}, errors.New("port must be between 1 and 65535")
	}

	var connectAddr, hostDisplay string
	switch host {
	case "127.0.0.1":
		connectAddr = fmt.Sprintf("127.0.0.1:%d", port)
		hostDisplay = "127.0.0.1"
	case "localhost":
		connectAddr = fmt.Sprintf("127.0.0.1:%d", port)
		hostDisplay = "localhost"
	case "::1":
		connectAddr = fmt.Sprintf("[::1]:%d", port)
		hostDisplay = "[::1]"
	default:
		return loopbackEndpoint{}, errors.New("local LLM endpoint must strictly target loopback (127.0.0.1, localhost, or [::1])")
	}

	return loopbackEndpoint{
		DisplayBase: fmt.Sprintf("http://%s:%d", hostDisplay, port),
		HostHeader:  fmt.Sprintf("%s:%d", hostDisplay, port),
		ConnectAddr: connectAddr,
		Port:        port,
	}, nil
}

func newLoopbackHTTPClient(ep loopbackEndpoint, timeout time.Duration) *http.Client {
	dialer := &net.Dialer{Timeout: 3 * time.Second}
	transport := &http.Transport{
		DialContext: func(ctx context.Context, network, _ string) (net.Conn, error) {
			return dialer.DialContext(ctx, "tcp", ep.ConnectAddr)
		},
		DisableKeepAlives:      true,
		DisableCompression:     true,
		MaxResponseHeaderBytes: 16 * 1024,
	}
	return &http.Client{
		Transport: transport,
		Timeout:   timeout,
		CheckRedirect: func(*http.Request, []*http.Request) error {
			return http.ErrUseLastResponse
		},
	}
}

func probeLocalLLMModels(ctx context.Context, endpointURL string) (string, []string, error) {
	ep, err := parseLoopbackEndpoint(endpointURL)
	if err != nil {
		return "", nil, err
	}
	client := newLoopbackHTTPClient(ep, 5*time.Second)
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, ep.DisplayBase+"/v1/models", nil)
	if err != nil {
		return "", nil, err
	}
	req.Host = ep.HostHeader
	req.Header.Set("Accept", "application/json")
	req.Header.Set("Accept-Encoding", "identity")

	resp, err := client.Do(req)
	if err != nil {
		return "", nil, fmt.Errorf("unable to reach local LLM server at %s: %w", ep.DisplayBase, err)
	}
	defer resp.Body.Close()
	if resp.StatusCode >= 300 && resp.StatusCode < 400 {
		return "", nil, errors.New("local LLM server redirects are blocked for security")
	}
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return "", nil, fmt.Errorf("local LLM server returned HTTP %d on /v1/models", resp.StatusCode)
	}
	body, err := io.ReadAll(io.LimitReader(resp.Body, maxLLMResponseBytes+1))
	if err != nil {
		return "", nil, err
	}
	if len(body) > maxLLMResponseBytes {
		return "", nil, errors.New("local LLM server response exceeded 256 KiB cap")
	}

	var parsed struct {
		Data []struct {
			ID string `json:"id"`
		} `json:"data"`
		Models []struct {
			Name string `json:"name"`
			ID   string `json:"id"`
		} `json:"models"`
	}
	if err := json.Unmarshal(body, &parsed); err != nil {
		return "", nil, errors.New("local LLM server returned invalid JSON on /v1/models")
	}
	capHint := len(parsed.Data) + len(parsed.Models)
	if capHint > 64 {
		capHint = 64
	}
	models := make([]string, 0, capHint)
	seen := make(map[string]struct{})
	for _, d := range parsed.Data {
		id := sanitizeLLMText(d.ID, 128)
		if id != "" {
			if _, ok := seen[id]; !ok {
				seen[id] = struct{}{}
				models = append(models, id)
				if len(models) >= 64 {
					break
				}
			}
		}
	}
	if len(models) == 0 {
		for _, m := range parsed.Models {
			rawID := m.Name
			if strings.TrimSpace(rawID) == "" {
				rawID = m.ID
			}
			id := sanitizeLLMText(rawID, 128)
			if id != "" {
				if _, ok := seen[id]; !ok {
					seen[id] = struct{}{}
					models = append(models, id)
					if len(models) >= 64 {
						break
					}
				}
			}
		}
	}
	return ep.DisplayBase, models, nil
}

func sanitizeLLMText(raw string, maxRunes int) string {
	var b strings.Builder
	count := 0
	for _, r := range raw {
		if r < 0x20 || r == 0x7f {
			continue
		}
		if count >= maxRunes {
			break
		}
		b.WriteRune(r)
		count++
	}
	return strings.TrimSpace(b.String())
}

func refineWallsViaLocalLLM(ctx context.Context, endpointURL, requestedModel, systemPrompt, userPrompt string) (string, []model.ProposedWall, string, error) {
	ep, err := parseLoopbackEndpoint(endpointURL)
	if err != nil {
		return "", nil, "", err
	}
	modelName := sanitizeLLMText(requestedModel, 128)
	if modelName == "" {
		if _, models, probeErr := probeLocalLLMModels(ctx, ep.DisplayBase); probeErr == nil && len(models) > 0 {
			modelName = models[0]
		}
	}
	if modelName == "" {
		modelName = "local-model"
	}

	reqPayload := map[string]any{
		"model":       modelName,
		"temperature": 0.1,
		"max_tokens":  768,
		"stream":      false,
		"messages": []map[string]string{
			{"role": "system", "content": systemPrompt},
			{"role": "user", "content": userPrompt},
		},
	}
	rawBody, err := json.Marshal(reqPayload)
	if err != nil {
		return "", nil, "", err
	}

	client := newLoopbackHTTPClient(ep, 45*time.Second)
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, ep.DisplayBase+"/v1/chat/completions", bytes.NewReader(rawBody))
	if err != nil {
		return "", nil, "", err
	}
	req.Host = ep.HostHeader
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Accept", "application/json")
	req.Header.Set("Accept-Encoding", "identity")

	resp, err := client.Do(req)
	if err != nil {
		return "", nil, "", fmt.Errorf("unable to reach local LLM server at %s: %w", ep.DisplayBase, err)
	}
	defer resp.Body.Close()
	if resp.StatusCode >= 300 && resp.StatusCode < 400 {
		return "", nil, "", errors.New("local LLM server redirects are blocked for security")
	}
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return "", nil, "", fmt.Errorf("local LLM server returned HTTP %d on /v1/chat/completions", resp.StatusCode)
	}
	body, err := io.ReadAll(io.LimitReader(resp.Body, maxLLMResponseBytes+1))
	if err != nil {
		return "", nil, "", err
	}
	if len(body) > maxLLMResponseBytes {
		return "", nil, "", errors.New("local LLM server response exceeded 256 KiB cap")
	}

	var parsed struct {
		Model   string `json:"model"`
		Choices []struct {
			Message struct {
				Content string `json:"content"`
			} `json:"message"`
		} `json:"choices"`
	}
	if err := json.Unmarshal(body, &parsed); err != nil {
		return "", nil, "", errors.New("local LLM server returned invalid JSON on /v1/chat/completions")
	}
	if len(parsed.Choices) == 0 || strings.TrimSpace(parsed.Choices[0].Message.Content) == "" {
		return "", nil, "", errors.New("local LLM response missing choices[0].message.content")
	}
	usedModel := sanitizeLLMText(parsed.Model, 128)
	if usedModel == "" {
		usedModel = modelName
	}
	content := parsed.Choices[0].Message.Content
	proposals, err := extractProposedWallsFromText(content)
	if err != nil {
		return "", nil, "", err
	}
	return usedModel, proposals, content, nil
}

func extractProposedWallsFromText(raw string) ([]model.ProposedWall, error) {
	cleaned := stripThinkBlocks(raw)
	candidate := extractCodeFence(cleaned)
	if candidate == "" {
		candidate = strings.TrimSpace(cleaned)
	}

	if walls, err := parseProposedWallsBytes([]byte(candidate)); err == nil {
		return walls, nil
	}
	if a, b := strings.IndexByte(candidate, '{'), strings.LastIndexByte(candidate, '}'); a >= 0 && b > a {
		if walls, err := parseProposedWallsBytes([]byte(candidate[a : b+1])); err == nil {
			return walls, nil
		}
	}
	if a, b := strings.IndexByte(candidate, '['), strings.LastIndexByte(candidate, ']'); a >= 0 && b > a {
		if walls, err := parseProposedWallsBytes([]byte(candidate[a : b+1])); err == nil {
			return walls, nil
		}
	}
	return nil, errors.New("LLM output did not contain valid JSON wall segments")
}

func parseProposedWallsBytes(data []byte) ([]model.ProposedWall, error) {
	type rawProposedWall struct {
		X1         *float64 `json:"x1"`
		Y1         *float64 `json:"y1"`
		X2         *float64 `json:"x2"`
		Y2         *float64 `json:"y2"`
		Kind       string   `json:"kind"`
		Material   string   `json:"material"`
		Confidence float64  `json:"confidence"`
	}
	trimmed := bytes.TrimSpace(data)
	var rawList []rawProposedWall
	if len(trimmed) > 0 && trimmed[0] == '[' {
		if err := json.Unmarshal(trimmed, &rawList); err != nil {
			return nil, err
		}
	} else {
		var wrapper struct {
			Walls []rawProposedWall `json:"walls"`
		}
		if err := json.Unmarshal(trimmed, &wrapper); err != nil {
			return nil, err
		}
		if wrapper.Walls == nil {
			return nil, errors.New("missing walls array")
		}
		rawList = wrapper.Walls
	}

	capHint := len(rawList)
	if capHint > 64 {
		capHint = 64
	}
	out := make([]model.ProposedWall, 0, capHint)
	for i, rw := range rawList {
		if i >= 256 || len(out) >= 64 {
			break
		}
		if rw.X1 == nil || rw.Y1 == nil || rw.X2 == nil || rw.Y2 == nil {
			continue
		}
		x1, y1, x2, y2 := *rw.X1, *rw.Y1, *rw.X2, *rw.Y2
		if math.IsNaN(x1) || math.IsInf(x1, 0) ||
			math.IsNaN(y1) || math.IsInf(y1, 0) ||
			math.IsNaN(x2) || math.IsInf(x2, 0) ||
			math.IsNaN(y2) || math.IsInf(y2, 0) {
			continue
		}
		kind := strings.ToLower(strings.TrimSpace(rw.Kind))
		if kind == "" {
			kind = "partition"
		}
		mat := strings.ToLower(strings.TrimSpace(rw.Material))
		if mat == "" {
			mat = "drywall"
		}
		conf := rw.Confidence
		if conf <= 0 || math.IsNaN(conf) || math.IsInf(conf, 0) {
			conf = 0.78
		}
		out = append(out, model.ProposedWall{
			X1:         x1,
			Y1:         y1,
			X2:         x2,
			Y2:         y2,
			Kind:       kind,
			Material:   mat,
			Confidence: conf,
		})
	}
	return out, nil
}

func asciiLowerBytes(s string) string {
	b := []byte(s)
	for i, c := range b {
		if c >= 'A' && c <= 'Z' {
			b[i] = c + ('a' - 'A')
		}
	}
	return string(b)
}

func stripThinkBlocks(s string) string {
	lower := asciiLowerBytes(s)
	var b strings.Builder
	b.Grow(len(s))
	pos := 0
	for {
		relStart := strings.Index(lower[pos:], "<think>")
		if relStart < 0 {
			b.WriteString(s[pos:])
			break
		}
		start := pos + relStart
		b.WriteString(s[pos:start])
		if relEnd := strings.Index(lower[start:], "</think>"); relEnd >= 0 {
			pos = start + relEnd + len("</think>")
		} else {
			break
		}
	}
	return b.String()
}

func extractCodeFence(s string) string {
	start := strings.Index(s, "```")
	if start < 0 {
		return ""
	}
	after := s[start+3:]
	if nl := strings.IndexByte(after, '\n'); nl >= 0 {
		after = after[nl+1:]
	}
	end := strings.Index(after, "```")
	if end < 0 {
		return ""
	}
	return strings.TrimSpace(after[:end])
}
