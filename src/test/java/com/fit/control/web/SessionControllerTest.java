package com.fit.control.web;

import static org.assertj.core.api.Assertions.assertThat;
import static org.springframework.test.web.servlet.request.MockMvcRequestBuilders.get;
import static org.springframework.test.web.servlet.request.MockMvcRequestBuilders.patch;
import static org.springframework.test.web.servlet.request.MockMvcRequestBuilders.post;
import static org.springframework.test.web.servlet.result.MockMvcResultMatchers.content;
import static org.springframework.test.web.servlet.result.MockMvcResultMatchers.jsonPath;
import static org.springframework.test.web.servlet.result.MockMvcResultMatchers.status;

import java.time.Duration;
import java.time.Instant;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.DisplayName;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.http.MediaType;
import org.springframework.test.web.servlet.MockMvc;
import org.springframework.test.web.servlet.MvcResult;
import org.springframework.test.web.servlet.setup.MockMvcBuilders;
import org.springframework.web.context.WebApplicationContext;
import tools.jackson.databind.JsonNode;
import tools.jackson.databind.ObjectMapper;

/**
 * 관제실 REST API(SessionController) 및 정적 웹 UI 서빙 통합 테스트.
 * 어댑터 조회, 세션 생성→상태 전이→확인 필요 필터→읽음/설정 변경/취소, 그리고 400/404 오류 응답을 검증한다.
 */
@SpringBootTest
@DisplayName("관제실 REST API(SessionController) 통합 테스트")
class SessionControllerTest {

    @Autowired
    private WebApplicationContext webApplicationContext;

    @Autowired
    private ObjectMapper objectMapper;

    private MockMvc mockMvc;

    @BeforeEach
    void setUp() {
        this.mockMvc = MockMvcBuilders.webAppContextSetup(webApplicationContext).build();
    }

    @Test
    @DisplayName("루트 경로(/)는 로컬 웹 관제실 HTML 페이지를 반환한다")
    void servesControlRoomIndexPage() throws Exception {
        mockMvc.perform(get("/index.html"))
                .andExpect(status().isOk())
                .andExpect(content().string(org.hamcrest.Matchers.containsString("FIT Control Room")));
    }

    @Test
    @DisplayName("등록된 어댑터 목록은 내장 체험 하네스와 Claude·AGY·Codex 구독 CLI 어댑터를 등록 순서대로 돌려준다")
    void listsAllRegisteredAdapters() throws Exception {
        mockMvc.perform(get("/api/adapters"))
                .andExpect(status().isOk())
                .andExpect(jsonPath("$[*].id", org.hamcrest.Matchers.contains(
                        "fit-demo", "claude-cli", "agy-cli", "codex-cli")));
    }

    @Test
    @DisplayName("어댑터 목록은 CLI별 모델 목록과 기본 모델을 함께 내려주고, 체험 하네스는 모델 선택이 없다")
    void listsModelOptionsPerAdapter() throws Exception {
        mockMvc.perform(get("/api/adapters"))
                .andExpect(status().isOk())
                .andExpect(jsonPath("$[?(@.id == 'claude-cli')].models[*]",
                        org.hamcrest.Matchers.contains("fable", "opus", "sonnet", "haiku")))
                .andExpect(jsonPath("$[?(@.id == 'agy-cli')].models[*]",
                        org.hamcrest.Matchers.hasItems("gemini-4-hydrogen-low", "claude-opus-5-5-high")))
                .andExpect(jsonPath("$[?(@.id == 'agy-cli')].defaultModel",
                        org.hamcrest.Matchers.contains("gemini-4-hydrogen-low")))
                .andExpect(jsonPath("$[?(@.id == 'codex-cli')].models[*]",
                        org.hamcrest.Matchers.contains("gpt-5.6-luna", "gpt-5.6-terra")))
                .andExpect(jsonPath("$[?(@.id == 'fit-demo')].models[*]", org.hamcrest.Matchers.empty()));
    }

    @Test
    @DisplayName("세션 생성 후 확인 필요 필터 조회, 읽음 처리, 자율성·알림 설정 변경, 취소 흐름이 REST API로 동작한다")
    void executesFullSessionLifecycleOverRestApi() throws Exception {
        // 1. 확인 필요 세션 생성
        String needsBody = """
                {
                  "adapterId": "fit-demo",
                  "title": "승인 게이트 검증",
                  "prompt": "운영 반영 전 승인 요청",
                  "autonomyLevel": "ASSISTED",
                  "notificationLevel": "ERRORS_AND_APPROVALS"
                }
                """;
        MvcResult needsCreate = mockMvc.perform(post("/api/sessions")
                        .contentType(MediaType.APPLICATION_JSON)
                        .content(needsBody))
                .andExpect(status().isCreated())
                .andExpect(jsonPath("$.adapterId").value("fit-demo"))
                .andReturn();
        String needsId = objectMapper.readTree(needsCreate.getResponse().getContentAsString()).get("id").asString();

        JsonNode needsSnapshot = pollUntilStatus(needsId, "NEEDS_REVIEW");
        assertThat(needsSnapshot.get("shouldNotify").asBoolean()).isTrue();

        // needsReviewOnly=true 필터에 해당 세션이 포함되는지 확인
        mockMvc.perform(get("/api/sessions").param("needsReviewOnly", "true"))
                .andExpect(status().isOk())
                .andExpect(jsonPath("$[?(@.id == '" + needsId + "')].status")
                        .value(org.hamcrest.Matchers.hasItem("NEEDS_REVIEW")));

        // 2. 취소 API로 NEEDS_REVIEW 세션 취소
        mockMvc.perform(post("/api/sessions/{id}/cancel", needsId))
                .andExpect(status().isOk())
                .andExpect(jsonPath("$.status").value("CANCELLED"));

        // 3. 정상 완료 세션 생성 -> UNREAD -> 설정 변경 -> 읽음(DONE)
        String normalBody = """
                {
                  "adapterId": "fit-demo",
                  "title": "정상 조회",
                  "prompt": "프로젝트 구조 조회",
                  "autonomyLevel": "ASSISTED",
                  "notificationLevel": "ERRORS_AND_APPROVALS"
                }
                """;
        MvcResult normalCreate = mockMvc.perform(post("/api/sessions")
                        .contentType(MediaType.APPLICATION_JSON)
                        .content(normalBody))
                .andExpect(status().isCreated())
                .andReturn();
        String normalId = objectMapper.readTree(normalCreate.getResponse().getContentAsString()).get("id").asString();

        pollUntilStatus(normalId, "UNREAD");

        String prefBody = """
                {
                  "autonomyLevel": "AUTO",
                  "notificationLevel": "ALL"
                }
                """;
        mockMvc.perform(patch("/api/sessions/{id}/preferences", normalId)
                        .contentType(MediaType.APPLICATION_JSON)
                        .content(prefBody))
                .andExpect(status().isOk())
                .andExpect(jsonPath("$.autonomyLevel").value("AUTO"))
                .andExpect(jsonPath("$.notificationLevel").value("ALL"))
                .andExpect(jsonPath("$.shouldNotify").value(true));

        mockMvc.perform(post("/api/sessions/{id}/read", normalId))
                .andExpect(status().isOk())
                .andExpect(jsonPath("$.status").value("DONE"));
    }

    @Test
    @DisplayName("잘못된 요청(알 수 없는 어댑터·지원하지 않는 모델)은 400 Bad Request, 존재하지 않는 세션 ID는 404 Not Found를 반환한다")
    void returns400And404ForInvalidRequests() throws Exception {
        String badBody = """
                {
                  "adapterId": "unknown-agent",
                  "prompt": "테스트"
                }
                """;
        mockMvc.perform(post("/api/sessions")
                        .contentType(MediaType.APPLICATION_JSON)
                        .content(badBody))
                .andExpect(status().isBadRequest())
                .andExpect(jsonPath("$.error").isNotEmpty());

        String unsupportedModelBody = """
                {
                  "adapterId": "fit-demo",
                  "model": "sonnet",
                  "prompt": "테스트"
                }
                """;
        mockMvc.perform(post("/api/sessions")
                        .contentType(MediaType.APPLICATION_JSON)
                        .content(unsupportedModelBody))
                .andExpect(status().isBadRequest())
                .andExpect(jsonPath("$.error", org.hamcrest.Matchers.containsString("지원하지 않는 모델")));

        mockMvc.perform(get("/api/sessions/sess-nonexistent"))
                .andExpect(status().isNotFound())
                .andExpect(jsonPath("$.error").isNotEmpty());
    }

    private JsonNode pollUntilStatus(String sessionId, String expectedStatus) throws Exception {
        Instant deadline = Instant.now().plus(Duration.ofSeconds(5));
        JsonNode latest = fetchSession(sessionId);
        while (!expectedStatus.equals(latest.get("status").asString()) && Instant.now().isBefore(deadline)) {
            Thread.sleep(30);
            latest = fetchSession(sessionId);
        }
        assertThat(latest.get("status").asString()).isEqualTo(expectedStatus);
        return latest;
    }

    private JsonNode fetchSession(String sessionId) throws Exception {
        MvcResult result = mockMvc.perform(get("/api/sessions/{id}", sessionId))
                .andExpect(status().isOk())
                .andReturn();
        return objectMapper.readTree(result.getResponse().getContentAsString());
    }
}
