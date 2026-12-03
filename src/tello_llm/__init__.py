"""DJI Tello × マルチモーダルLLM 音声対話ドローン制御 Web アプリ。"""

from loguru import logger

__version__ = "0.1.0"

# 本アプリの記録（Loguru）は、main._setup_logging() が出し先を整えてから出す。
# それまでは止めておき、パッケージを import しただけの試験・スクリプトに DEBUG の行を流さない。
logger.disable("tello_llm")
