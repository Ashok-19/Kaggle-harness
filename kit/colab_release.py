# Release one Colab VM by endpoint with google-colab-cli's own client (docs/colab.md): used only
# for a VM that appeared without a harness name during the harness's own failed `colab new`.
import sys
from colab_cli.common import state

state.client.unassign(sys.argv[1])
print('HKCOLAB {"released": true}')
