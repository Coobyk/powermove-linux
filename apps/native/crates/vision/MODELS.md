# pm-vision models

Powermove off macOS finds faces and people's upper bodies with these two
models from the [OpenCV Zoo](https://github.com/opencv/opencv_zoo) (commit
`48b10fa505aeb51fbd127fc60a5c660040e823b7`), run in-process by
[tract](https://github.com/sonos/tract). They are fetched on first use (or by
`apps/native/scripts/linux-vision-models.sh`), checked by SHA-256, and are
not part of this repository.

| File | Model | Licence | SHA-256 |
|---|---|---|---|
| `face_detection_yunet_2023mar.onnx` | YuNet (Shiqi Yu et al.), faces | MIT | `8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4` |
| `object_detection_nanodet_2022nov.onnx` | NanoDet-Plus-m 1.5x 416 (RangiLyu), COCO objects; `person` is read | Apache-2.0 | `4b82da9944b88577175ee23a459dce2e26e6e4be573def65b1055dc2d9720186` |

YuNet: <https://github.com/ShiqiYu/libfacedetection.train> (MIT).
NanoDet: <https://github.com/RangiLyu/nanodet> (Apache-2.0).
