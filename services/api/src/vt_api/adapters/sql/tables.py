"""Tables, in portable SQL (SQLite now, Postgres later). Changes go through a migration in
`migrations/versions`; a test checks that the two agree."""

from datetime import datetime

from sqlalchemy import (
    Boolean,
    CheckConstraint,
    DateTime,
    Float,
    Integer,
    LargeBinary,
    MetaData,
    String,
    false,
    func,
)
from sqlalchemy.orm import DeclarativeBase, Mapped, mapped_column

# Named constraints, so later migrations can alter them on any engine.
NAMING = {
    "ix": "ix_%(column_0_label)s",
    "uq": "uq_%(table_name)s_%(column_0_name)s",
    "ck": "ck_%(table_name)s_%(constraint_name)s",
    "fk": "fk_%(table_name)s_%(column_0_name)s_%(referred_table_name)s",
    "pk": "pk_%(table_name)s",
}


class Base(DeclarativeBase):
    metadata = MetaData(naming_convention=NAMING)


def _updated_at() -> Mapped[datetime]:
    return mapped_column(DateTime(timezone=True), server_default=func.now(), onupdate=func.now())


class LlmProviderRow(Base):
    """One registered chat model provider. The environment's (`VT_LLM_*`) is never stored."""

    __tablename__ = "llm_providers"

    id: Mapped[str] = mapped_column(String(40), primary_key=True)
    position: Mapped[int] = mapped_column(Integer)
    """Creation order, the order the settings screen lists them in."""
    name: Mapped[str] = mapped_column(String(60))
    kind: Mapped[str] = mapped_column(String(40))
    base_url: Mapped[str] = mapped_column(String(2048))
    api_key: Mapped[bytes | None] = mapped_column(LargeBinary)
    """Sealed with `SecretBox`, bound to `id` and `base_url`; `None` without a key."""
    updated_at: Mapped[datetime] = _updated_at()


class LlmTaskRow(Base):
    """The provider and model of one AI task. No row: the task follows the conversation. No
    foreign key: a task may use the environment's provider, which has no row."""

    __tablename__ = "llm_tasks"

    task: Mapped[str] = mapped_column(String(20), primary_key=True)
    provider_id: Mapped[str] = mapped_column(String(40))
    model: Mapped[str] = mapped_column(String(200))
    updated_at: Mapped[datetime] = _updated_at()


class LearnerProfileRow(Base):
    """Level and explanation language. A single row."""

    __tablename__ = "learner_profile"
    __table_args__ = (CheckConstraint("id = 1", name="single_row"),)

    id: Mapped[int] = mapped_column(primary_key=True)
    level: Mapped[str] = mapped_column(String(2))
    explanations: Mapped[str] = mapped_column(String(10))
    updated_at: Mapped[datetime] = _updated_at()


class SpeechSettingsRow(Base):
    """Speech engine, models, voice, speed and turn length. A single row."""

    __tablename__ = "speech_settings"
    __table_args__ = (CheckConstraint("id = 1", name="single_row"),)

    id: Mapped[int] = mapped_column(primary_key=True)
    stt_model: Mapped[str] = mapped_column(String(200))
    # A row saved before the engine choice reads back as Speaches, with no GPU model chosen
    # yet (""): the speech service reads that as the configured one (`VT_STT_GPU_MODEL`).
    stt_engine: Mapped[str] = mapped_column(String(20), server_default="openai")
    stt_gpu_model: Mapped[str] = mapped_column(String(200), server_default="")
    tts_model: Mapped[str] = mapped_column(String(200))
    tts_voice: Mapped[str] = mapped_column(String(100))
    tts_speed: Mapped[float] = mapped_column(Float)
    max_turn_s: Mapped[int] = mapped_column(Integer)
    updated_at: Mapped[datetime] = _updated_at()


class NotebookSettingsRow(Base):
    """The learning folder and the Automatic material switch. A single row."""

    __tablename__ = "notebook_settings"
    __table_args__ = (CheckConstraint("id = 1", name="single_row"),)

    id: Mapped[int] = mapped_column(primary_key=True)
    folder: Mapped[str | None] = mapped_column(String(1024))
    """`None`: `VT_NOTES_DIR`."""
    auto_material: Mapped[bool] = mapped_column(Boolean, server_default=false())
    updated_at: Mapped[datetime] = _updated_at()
