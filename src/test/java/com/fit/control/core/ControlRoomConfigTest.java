package com.fit.control.core;

import static org.assertj.core.api.Assertions.assertThat;

import org.junit.jupiter.api.DisplayName;
import org.junit.jupiter.api.Test;

/**
 * application.properties의 쉼표 구분 모델 목록(fit.cli.*-models) 파싱 규칙 단위 테스트.
 */
@DisplayName("관제실 조립 설정(ControlRoomConfig) 모델 목록 파싱 테스트")
class ControlRoomConfigTest {

    @Test
    @DisplayName("쉼표 구분 모델 목록은 앞뒤 공백·빈 값·중복을 정리해 원래 순서대로 나눈다")
    void splitsModelListTrimmingBlanksAndDuplicates() {
        assertThat(ControlRoomConfig.splitModels(" opus, sonnet ,,haiku, opus ,"))
                .containsExactly("opus", "sonnet", "haiku");
    }

    @Test
    @DisplayName("모델 목록이 비어 있으면 빈 목록을 돌려줘 모델 선택을 끈다")
    void returnsEmptyListForBlankModelList() {
        assertThat(ControlRoomConfig.splitModels("")).isEmpty();
        assertThat(ControlRoomConfig.splitModels("  ,  ")).isEmpty();
    }
}
