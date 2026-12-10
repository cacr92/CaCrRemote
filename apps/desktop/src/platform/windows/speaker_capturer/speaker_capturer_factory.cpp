#include "speaker_capturer_factory.h"

#include "speaker_capturer_wasapi.h"

namespace cacrremote {

SpeakerCapturer* SpeakerCapturerFactory::Create() {
  return new SpeakerCapturerWasapi();
}

}  // namespace cacrremote
